"""Personal data: email addresses, US Social Security numbers, payment cards, IBANs, phone
numbers, street addresses and the account name inside a home-folder path.

A port of `fm-redact/src/pii.rs`.
"""

from __future__ import annotations

import re
from typing import Any, List, Optional, Sequence, Tuple

from ._scrub_core import (
    CAT_ADDRESS,
    CAT_CREDIT_CARD,
    CAT_EMAIL,
    CAT_IBAN,
    CAT_PHONE,
    CAT_SSN,
    PLACEHOLDER_ADDRESS,
    PLACEHOLDER_CREDIT_CARD,
    PLACEHOLDER_EMAIL,
    PLACEHOLDER_IBAN,
    PLACEHOLDER_PHONE,
    PLACEHOLDER_SSN,
    PLACEHOLDER_USER,
    Summary,
    ascii_lower,
    group,
    rx,
    scan,
    window_before,
)

_EMAIL_RE = rx(
    r"(^|[^A-Za-z0-9._%+-])([A-Za-z0-9._%+-]{1,64}@(?:[A-Za-z0-9-]{1,63}\.)+([A-Za-z]{2,24}))"
)

# File extensions that look like a top-level domain in the name of a double-density image.
_FILE_EXTENSIONS = frozenset(
    {
        "png", "jpg", "jpeg", "gif", "svg", "webp", "ico", "css", "js", "ts", "tsx", "jsx",
        "json", "map", "md", "txt", "html", "yml", "yaml", "lock", "toml", "py", "rs", "go", "rb",
    }
)

_SSN_RE = rx(r"(^|[^0-9A-Za-z-])([0-9]{3}-[0-9]{2}-[0-9]{4})($|[^0-9A-Za-z-])")

_SSN_LABELLED_RE = rx(
    r"(?i)((?:^|[^A-Za-z0-9])(?:ssn|ss#|social security(?: number| no\.?)?|itin|tax ?id)"
    r"""\\*["']?\s*(?:number|no\.?)?\s*[:=#]?\s*\\*["']?)([0-9]{3}[ .-]?[0-9]{2}[ .-]?[0-9]{4})($|[^0-9])"""
)

_NOT_SSN_CONTEXT_RE = rx(
    r"(?i)part|model|sku|order|serial|item|ref|isbn|ticket|case|invoice|tracking|catalog|p/n|no\."
)

_CARD_RE = rx(r"(^|[^0-9A-Za-z.+-])([0-9](?:(?:\r?\n|[ \t.-])?[0-9]){12,40})($|[^0-9A-Za-z])")

_DIGIT_GROUP_RE = re.compile(r"[0-9]+")

_TRACK_RE = rx(r"(%B)([0-9]{13,19})(\^)")

_IBAN_RE = rx(
    r"(^|[^A-Za-z0-9])([A-Z]{2}[0-9]{2}(?: ?[A-Z0-9]{4}){2,7}(?: ?[A-Z0-9]{1,3})?)($|[^A-Za-z0-9])"
)

_PHONE_RES = (
    rx(r"((?:^|[^A-Za-z0-9])tel:)(\+?[0-9][0-9().-]{6,18}[0-9])"),
    rx(r"(^|[^A-Za-z0-9+])(\+[1-9](?:[ .-]?\(?[0-9]\)?){7,14})"),
    rx(r"(^|[^0-9A-Za-z])(\([2-9][0-9]{2}\) ?[0-9]{3}[-. ][0-9]{4})"),
    rx(
        r"(?i)((?:^|[^A-Za-z0-9])(?:phone|mobile|mob|cell|tel|telephone|fax|whatsapp|contact number|call me at)"
        r"""\\*["']?\s*[.:=#]?\s*\\*["']?)(\+?[0-9(][0-9 ().-]{6,18}[0-9])"""
    ),
)

_US_ADDRESS_RE = rx(
    r"(^|[^A-Za-z0-9])([0-9]{1,6} [A-Z][A-Za-z']+(?: [A-Z][A-Za-z']+){0,3} "
    r"(?:Street|St|Avenue|Ave|Road|Rd|Lane|Ln|Drive|Dr|Court|Ct|Boulevard|Blvd|Way|Place|Pl|Terrace|Ter"
    r"|Circle|Cir|Highway|Hwy|Parkway|Pkwy|Square|Sq|Trail|Trl)\.?"
    r"[^\r\n]{0,60}?[^A-Za-z0-9][A-Z]{2} [0-9]{5}(?:-[0-9]{4})?)"
)

_PO_BOX_RE = rx(
    r"(^|[^A-Za-z0-9])(P\.?O\.? Box [0-9]{1,7}(?:, [A-Za-z .]{2,40}, [A-Z]{2} [0-9]{5}(?:-[0-9]{4})?)?)"
)

_HOME_PATH_RE = rx(
    r"""((?:^|[^A-Za-z0-9._~%-])(?:/Users/|/home/|[A-Za-z]:(?:\\{1,2}|/)Users(?:\\{1,2}|/)))([^/\\\s"'<>:|*?]+)"""
)

_SHARED_HOME_NAMES = frozenset({"Shared", "Public", "Default"})

_NOT_DIGITS = re.compile(r"[^0-9]+")


def digits_of(text: str) -> List[int]:
    return [ord(ch) - 48 for ch in _NOT_DIGITS.sub("", text)]


def _prefix(digits: Sequence[int], k: int) -> int:
    value = 0
    for d in digits[:k]:
        value = value * 10 + d
    return value


def is_card_shape(digits: Sequence[int]) -> bool:
    """Says whether the leading digits and the length match a card network."""
    n = len(digits)
    if n < 12:
        return False
    p1, p2, p3, p4 = (_prefix(digits, k) for k in (1, 2, 3, 4))
    if p1 == 4:
        return n in (13, 16, 19)
    if 51 <= p2 <= 55 or 2221 <= p4 <= 2720:
        return n == 16
    if p2 == 34 or p2 == 37:
        return n == 15
    if p4 == 6011 or p2 == 65 or 644 <= p3 <= 649 or p2 == 62 or 3528 <= p4 <= 3589:
        return 16 <= n <= 19
    if 300 <= p3 <= 305 or p2 in (36, 38, 39):
        return 14 <= n <= 19
    if p2 == 50 or 56 <= p2 <= 69:
        return 12 <= n <= 19
    return False


def is_valid_luhn(digits: Sequence[int]) -> bool:
    """Standard Luhn checksum validation for payment card numbers (13 to 19 digits)."""
    if len(digits) < 13 or len(digits) > 19:
        return False
    total = 0
    double = False
    for d in reversed(digits):
        if d > 9:
            return False
        val = d
        if double:
            val *= 2
            if val > 9:
                val -= 9
        total += val
        double = not double
    return total % 10 == 0


def is_card_number(digits: Sequence[int]) -> bool:
    """Says whether the digits are a plausible card number: a known network and a valid check
    digit."""
    return len(digits) >= 13 and is_card_shape(digits) and is_valid_luhn(digits)


def _separators_agree(text: str) -> bool:
    seen: Optional[str] = None
    for ch in text:
        if "0" <= ch <= "9" or ch == "\r":
            continue
        if seen is None:
            seen = ch
        elif seen != ch:
            return False
    return True


def _find_card(run: str) -> Optional[Tuple[int, int]]:
    """Finds the card number inside a run of digit groups. Returns its range within `run`."""
    groups = [(m.start(), m.end()) for m in _DIGIT_GROUP_RE.finditer(run)]
    # Every digit of the run in order, and `before[i]`, how many of them sit ahead of group `i`,
    # so the digits of any span of groups are a slice and need no rescan.
    all_digits = "".join(run[start:end] for start, end in groups)
    before = [0]
    for start, end in groups:
        before.append(before[-1] + end - start)
    for first in range(len(groups)):
        for last in range(len(groups) - 1, first - 1, -1):
            count = before[last + 1] - before[first]
            if count > 19:
                continue
            if count < 13:
                break
            digits = [ord(ch) - 48 for ch in all_digits[before[first] : before[last + 1]]]
            if not is_card_number(digits):
                continue
            start, end = groups[first][0], groups[last][1]
            decimal = (start > 0 and run[start - 1] == ".") or (end < len(run) and run[end] == ".")
            if not decimal and _separators_agree(run[start:end]):
                return start, end
    return None


def _iban_is_valid(candidate: str) -> bool:
    compact = candidate.replace(" ", "")
    if len(compact) < 15 or len(compact) > 34:
        return False
    rem = 0
    for ch in compact[4:] + compact[:4]:
        if "0" <= ch <= "9":
            rem = (rem * 10 + ord(ch) - 48) % 97
        else:
            rem = (rem * 100 + ord(ch) - 65 + 10) % 97
    return rem == 1


def _decide_email(text: str, m: Any) -> Any:
    address = group(m, 2)
    tld = ascii_lower(group(m, 3))
    # `ssh://deploy@host.example.com` names a login on a host, not a mailbox.
    in_url = text.endswith("://", 0, m.start(2))
    if in_url or address.startswith("git@") or tld in _FILE_EXTENSIONS:
        return None
    return group(m, 1) + PLACEHOLDER_EMAIL


def _decide_ssn(text: str, m: Any) -> Any:
    number = group(m, 2)
    at = m.start(2)
    invalid = number.startswith("000") or number[4:6] == "00" or number[7:] == "0000"
    if invalid or _NOT_SSN_CONTEXT_RE.search(window_before(text, at, 24)):
        return at + 1
    return group(m, 1) + PLACEHOLDER_SSN + group(m, 3)


def _decide_card(_t: str, m: Any) -> Any:
    run = group(m, 2)
    found = _find_card(run)
    if found is None:
        return None
    start, end = found
    return group(m, 1) + run[:start] + PLACEHOLDER_CREDIT_CARD + run[end:] + group(m, 3)


def _decide_track(_t: str, m: Any) -> Any:
    if not is_card_number(digits_of(group(m, 2))):
        return None
    return "%B" + PLACEHOLDER_CREDIT_CARD + "^"


def _decide_iban(_t: str, m: Any) -> Any:
    whole = group(m, 2)
    candidate = whole
    for _ in range(3):
        if _iban_is_valid(candidate):
            return group(m, 1) + PLACEHOLDER_IBAN + whole[len(candidate) :] + group(m, 3)
        cut = candidate.rfind(" ")
        if cut < 0:
            break
        candidate = candidate[:cut]
    return None


def _decide_phone(_t: str, m: Any) -> Any:
    raw = group(m, 2)
    number = raw.rstrip(".- (")
    count = len(digits_of(number))
    if count < 7 or count > 15:
        return None
    return group(m, 1) + PLACEHOLDER_PHONE + raw[len(number) :]


def scrub_pii(text: str, summary: Summary, digits: int) -> str:
    if "@" in text:
        text, hits = scan(text, _EMAIL_RE, _decide_email)
        summary.hit(CAT_EMAIL, hits)
    if digits < 7:
        return text

    ssn_hits = 0
    if digits >= 9:
        text, ssn_hits = scan(
            text, _SSN_LABELLED_RE, lambda _t, m: group(m, 1) + PLACEHOLDER_SSN + group(m, 3)
        )
    if digits >= 9 and "-" in text:
        text, hits = scan(text, _SSN_RE, _decide_ssn)
        ssn_hits += hits
    summary.hit(CAT_SSN, ssn_hits)

    if digits >= 12:
        text, card_hits = scan(text, _CARD_RE, _decide_card)
        if "%B" in text:
            text, hits = scan(text, _TRACK_RE, _decide_track)
            card_hits += hits
        summary.hit(CAT_CREDIT_CARD, card_hits)

        text, hits = scan(text, _IBAN_RE, _decide_iban)
        summary.hit(CAT_IBAN, hits)

    phone_hits = 0
    guards = ("tel:" in text, "+" in text, "(" in text, True)
    for pattern, wanted in zip(_PHONE_RES, guards):
        if not wanted:
            continue
        text, hits = scan(text, pattern, _decide_phone)
        phone_hits += hits
    summary.hit(CAT_PHONE, phone_hits)

    address_hits = 0
    for pattern in (_US_ADDRESS_RE, _PO_BOX_RE):
        if digits < 6 and " Box " not in text:
            break
        text, hits = scan(text, pattern, lambda _t, m: group(m, 1) + PLACEHOLDER_ADDRESS)
        address_hits += hits
    summary.hit(CAT_ADDRESS, address_hits)
    return text


def _decide_home(_t: str, m: Any) -> Any:
    name = group(m, 2)
    if name in _SHARED_HOME_NAMES or name.startswith("[REDACTED") or name.startswith("$"):
        return None
    return group(m, 1) + PLACEHOLDER_USER


def mask_home_paths(text: str) -> str:
    """Replaces the account name in `/Users/<name>/`, `/home/<name>/` and `C:\\Users\\<name>\\`
    paths. The rest of the path stays readable. This is not counted as a scrubbed secret."""
    if not ("/Users/" in text or "/home/" in text or "Users\\" in text):
        return text
    return scan(text, _HOME_PATH_RE, _decide_home)[0]
