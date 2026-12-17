"""Free-text rules for credentials: key blocks, vendor tokens, headers, cookies, `name = value`
pairs, command-line flags and wallet keys.

A port of `fm-redact/src/rules.rs`. The patterns are the Rust ones, compiled with `rx` so they
match the same text.
"""

from __future__ import annotations

from typing import Any, List, Optional, Pattern, Tuple

from ._scrub_core import (
    ASCII_WS,
    CAT_API_KEY,
    CAT_BASIC_AUTH,
    CAT_BEARER_TOKEN,
    CAT_BTC_WIF_KEY,
    CAT_EVM_PRIVKEY,
    CAT_HD_WALLET_KEY,
    CAT_JWT,
    CAT_PEM_PRIVKEY,
    CAT_SENSITIVE_FIELD,
    CAT_URL_CREDENTIALS,
    NAME_NONE,
    NAME_STRONG,
    PLACEHOLDER_API_KEY,
    PLACEHOLDER_BASIC_AUTH,
    PLACEHOLDER_BEARER_VALUE,
    PLACEHOLDER_BTC_WIF_KEY,
    PLACEHOLDER_EVM_PRIVKEY,
    PLACEHOLDER_HD_WALLET_KEY,
    PLACEHOLDER_JWT,
    PLACEHOLDER_PEM_PRIVKEY,
    PLACEHOLDER_SENSITIVE_FIELD,
    PLACEHOLDER_URL_CREDENTIALS,
    WS_CHARS,
    Summary,
    all_alpha,
    all_hex,
    ascii_lower,
    classify_name,
    group,
    has_digit,
    has_lower,
    has_upper,
    is_non_secret_value,
    is_opaque,
    is_path_like,
    is_private_key_name,
    looks_secret,
    name_decides,
    rx,
    scan,
    splice,
    value_is_secret_for,
    window_after,
    window_before,
)
from ._scrub_encoded import decode_base64_text

# ---------------------------------------------------------------------------------------------
# Private key blocks
# ---------------------------------------------------------------------------------------------

_PEM_FULL_RE = rx(
    r"-----BEGIN [A-Z0-9 -]*PRIVATE KEY[A-Z0-9 ]*-----[\s\S]*?-----END [A-Z0-9 -]*PRIVATE KEY[A-Z0-9 ]*-{0,5}"
)

# A key block that has lost its END line: the BEGIN line, optional headers, then every line
# that is still key material.
_PEM_OPEN_RE = rx(
    r"-----BEGIN [A-Z0-9 -]*PRIVATE KEY[A-Z0-9 ]*-----"
    r"(?:(?:\\[nr]|[ \t\r\n>|])*[A-Za-z][A-Za-z-]{2,20}: [^\r\n\\]{1,80})*"
    r"(?:(?:\\[nr]|[ \t\r\n>|])*[A-Za-z0-9+/=]{16,})*"
    r"(?:(?:\\[nr]|[ \t\r\n>|])+[A-Za-z0-9+/]{1,15}={0,2})?"
)

_PEM_END_RE = rx(r"-----END [A-Z0-9 -]*PRIVATE KEY[A-Z0-9 ]*-{0,5}")

_PUTTY_RE = rx(r"(Private-Lines: [0-9]+)((?:(?:\\[nr]|[\r\n])+[A-Za-z0-9+/=]{4,})+)")

_BASE64_CHARS = frozenset("ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/=")


def _pem_tail_start(text: str, end_marker: int) -> int:
    """Walks back from an END line over the key lines above it. Returns where the key starts."""
    start = end_marker
    p = end_marker
    while True:
        q = p
        while True:
            if q >= 2 and text[q - 2] == "\\" and text[q - 1] in "nr":
                q -= 2
            elif q >= 1 and text[q - 1] in " \t\r\n>|":
                q -= 1
            else:
                break
        line_end = q
        while q >= 1 and text[q - 1] in _BASE64_CHARS:
            q -= 1
        if line_end - q < 16:
            return start
        start = q
        p = q


def scrub_key_blocks(text: str, summary: Summary) -> str:
    if "PRIVATE KEY" in text:
        hits = 0
        for pattern in (_PEM_FULL_RE, _PEM_OPEN_RE):
            text, n = scan(text, pattern, lambda _t, _m: PLACEHOLDER_PEM_PRIVKEY)
            hits += n
        if "-----END " in text:
            spans: List[Tuple[int, int]] = []
            for m in _PEM_END_RE.finditer(text):
                floor = spans[-1][1] if spans else 0
                spans.append((max(_pem_tail_start(text, m.start()), floor), m.end()))
            if spans:
                out: List[str] = []
                cursor = 0
                for start, end in spans:
                    out.append(text[cursor:start])
                    out.append(PLACEHOLDER_PEM_PRIVKEY)
                    cursor = end
                out.append(text[cursor:])
                hits += len(spans)
                text = "".join(out)
        summary.hit(CAT_PEM_PRIVKEY, hits)
    if "Private-Lines: " in text:
        text, hits = scan(
            text, _PUTTY_RE, lambda _t, m: group(m, 1) + " " + PLACEHOLDER_PEM_PRIVKEY
        )
        summary.hit(CAT_PEM_PRIVKEY, hits)
    return text


# ---------------------------------------------------------------------------------------------
# URLs
# ---------------------------------------------------------------------------------------------

_URL_CREDS_RE = rx(
    r"""(?i)(^|[^A-Za-z0-9+.-])([a-z][a-z0-9+.-]{1,30}://)([^/\s?#@"<>']*:[^/\s?#@"<>']+|[^/\s:?#@"<>']{20,})(@)"""
)

_RPC_URL_RE = rx(
    r"""(?i)((?:https?|wss?)://(?:[^/\s@]+@)?[a-z0-9.-]*(?:alchemy\.com/v2/|infura\.io/(?:ws/)?v3/|quiknode\.pro/))([^\s/"'?#&<>),;}]+)"""
)

_LEGACY_QUERY_RE = rx(r"""(?i)([?&](?:api[_-]?key|apikey|token|secret)=)([^&\s"'<>#)]+)""")

# `?sig=` and `&X-Amz-Signature=`: a signature in a URL lets anyone who has the URL use it.
_SIGNED_QUERY_RE = rx(
    r"""(?i)([?&](?:[A-Za-z0-9_.-]{0,40}[_.-])?(?:sig|signature)=)([^&\s"'<>#)]{16,})"""
)

_WEBHOOK_RE = rx(
    r"(?i)https://(?:hooks\.slack\.com/(?:services|workflows|triggers)/[A-Za-z0-9/_-]{20,}"
    r"|(?:[a-z]+\.)?discord(?:app)?\.com/api/webhooks/[0-9]+/[A-Za-z0-9_-]+"
    r"""|[a-z0-9.-]*webhook\.office\.com/[^\s"'<>]+)"""
)

_PATH_TOKEN_RE = rx(
    r"(?i)(/(?:reset[-_]?password|password[-_]?reset|reset|verify(?:[-_]email)?|confirm(?:ation)?"
    r"|activate|activation|invite|invitation|magic(?:[-_]?link)?|unsubscribe|recover|share|token)/)"
    r"([A-Za-z0-9_~.=-]{20,})"
)


def scrub_urls(
    text: str,
    summary: Summary,
    rpc_key_category: str,
    rpc_placeholder: str,
    longest_run: int,
) -> str:
    if "://" in text:
        if "@" in text:

            def creds(_t: str, m: Any) -> Any:
                found = group(m, 3)
                if "[REDACTED:" in found or (":" not in found and not looks_secret(found, 20)):
                    return m.start(3)
                return group(m, 1) + group(m, 2) + PLACEHOLDER_URL_CREDENTIALS + "@"

            text, hits = scan(text, _URL_CREDS_RE, creds)
            summary.hit(CAT_URL_CREDENTIALS, hits)

        def rpc(_t: str, m: Any) -> Any:
            if "[REDACTED:" in group(m, 2):
                return None
            return splice(m, 1, 2, rpc_placeholder)

        text, hits = scan(text, _RPC_URL_RE, rpc)
        summary.hit(rpc_key_category, hits)
        if "https://" in text:
            text, hits = scan(text, _WEBHOOK_RE, lambda _t, _m: PLACEHOLDER_API_KEY)
            summary.hit(CAT_API_KEY, hits)
    if "=" in text and ("?" in text or "&" in text):

        def legacy(_t: str, m: Any) -> Any:
            if is_non_secret_value(group(m, 2)):
                return None
            return splice(m, 1, 2, rpc_placeholder)

        text, hits = scan(text, _LEGACY_QUERY_RE, legacy)
        summary.hit(rpc_key_category, hits)

        def signed(_t: str, m: Any) -> Any:
            if is_non_secret_value(group(m, 2)):
                return None
            return splice(m, 1, 2, PLACEHOLDER_SENSITIVE_FIELD)

        text, hits = scan(text, _SIGNED_QUERY_RE, signed)
        summary.hit(CAT_SENSITIVE_FIELD, hits)
    if longest_run >= 20 and "/" in text:

        def path_token(_t: str, m: Any) -> Any:
            token = group(m, 2)
            if token.startswith("0x") or not looks_secret(token, 20):
                return None
            return splice(m, 1, 2, PLACEHOLDER_SENSITIVE_FIELD)

        text, hits = scan(text, _PATH_TOKEN_RE, path_token)
        summary.hit(CAT_SENSITIVE_FIELD, hits)
    return text


# ---------------------------------------------------------------------------------------------
# Tokens
# ---------------------------------------------------------------------------------------------

_JWT_RE = rx(
    r"(^|[^A-Za-z0-9_-])(eyJ[A-Za-z0-9_-]{8,}\."
    r"(?:eyJ[A-Za-z0-9_-]{8,}(?:\.[A-Za-z0-9_-]*)?"
    r"|[A-Za-z0-9_-]*\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+))"
)

_AWS_PAIR_RE = rx(
    r"((?:AKIA|ASIA|ABIA|ACCA)[A-Z0-9]{16}[^A-Za-z0-9/+=](?:[\s\S]{0,200}?[^A-Za-z0-9/+=])?)([A-Za-z0-9/+]{40})($|[^A-Za-z0-9/+=])"
)

# Vendor token shapes. Order matters: a longer, more specific prefix comes before a shorter one.
VENDOR_TOKEN_PATTERNS = (
    r"sk-ant-[A-Za-z0-9_-]{16,}",
    r"sk-[A-Za-z0-9_-]{20,}",
    r"(?:sk|rk)_(?:live|test|prod)_[A-Za-z0-9]{8,}",
    r"whsec_[A-Za-z0-9+/=]{8,}",
    r"gh[pousr]_[A-Za-z0-9]{20,}",
    r"github_pat_[A-Za-z0-9_]{20,}",
    r"gl(?:pat|rt|dt|ft|soat|cbt|ptt|oas|imt|agent|ffct)-[A-Za-z0-9_.-]{20,}",
    r"GR1348941[A-Za-z0-9_-]{20,}",
    r"(?:AKIA|ASIA|ABIA|ACCA)[A-Z0-9]{16}",
    r"xox[baprseo]-[A-Za-z0-9-]{10,}",
    r"xoxe\.xox[bp]-[A-Za-z0-9-]{10,}",
    r"xoxe-[0-9]-[A-Za-z0-9]{20,}",
    r"xapp-[0-9]-[A-Za-z0-9-]{20,}",
    r"AIza[A-Za-z0-9_-]{35}",
    r"ya29\.[A-Za-z0-9_-]{20,}",
    r"GOCSPX-[A-Za-z0-9_-]{20,}",
    r"1//0[A-Za-z0-9_-]{30,}",
    r"npm_[A-Za-z0-9]{36}",
    r"pypi-AgEIcHlwaS5vcmc[A-Za-z0-9_-]{20,}",
    r"SG\.[A-Za-z0-9_-]{16,}\.[A-Za-z0-9_-]{16,}",
    r"SK[0-9a-f]{32}(?::[A-Za-z0-9]{32})?",
    r"hf_[A-Za-z0-9]{30,}",
    r"api_org_[A-Za-z0-9]{30,}",
    r"do[opr]_v1_[a-f0-9]{64}",
    r"HRKU-[A-Za-z0-9_-]{30,}",
    r"dapi[a-f0-9]{32}(?:-[0-9])?",
    r"shp(?:at|ca|pa|ss)_[a-fA-F0-9]{32}",
    r"sq0(?:atp|csp)-[A-Za-z0-9_-]{22,}",
    r"PMAK-[a-f0-9]{24}-[a-f0-9]{34}",
    r"dckr_pat_[A-Za-z0-9_-]{27,}",
    r"sntry[su]_[A-Za-z0-9+/=_-]{40,}",
    r"NR(?:AK|II|JS)-[A-Za-z0-9]{27,}",
    r"ATATT3[A-Za-z0-9_=-]{60,}",
    r"figd_[A-Za-z0-9_-]{30,}",
    r"lin_api_[A-Za-z0-9]{32,}",
    r"ntn_[A-Za-z0-9]{40,}",
    r"xai-[A-Za-z0-9]{40,}",
    r"gsk_[A-Za-z0-9]{40,}",
    r"r8_[A-Za-z0-9]{30,}",
    r"pplx-[A-Za-z0-9]{40,}",
    r"key-[0-9a-f]{32}",
    r"hv[sb]\.[A-Za-z0-9_-]{24,}",
    r"sb_secret_[A-Za-z0-9_-]{20,}",
    r"sbp_[a-f0-9]{40}",
    r"gl(?:c|sa)_[A-Za-z0-9+/=_]{32,}",
    r"pul-[a-f0-9]{40}",
    r"pscale_(?:tkn|pw|oauth)_[A-Za-z0-9_.-]{32,}",
    r"dp\.pt\.[A-Za-z0-9]{40,}",
    r"AGE-SECRET-KEY-1[A-Z0-9]{58}",
    r"fm_(?:live|local|sync)_[A-Za-z0-9_-]{12,}",
    r"[0-9]{5,16}:A[A-Za-z0-9_-]{34}",
    r"[A-Za-z0-9_~.]{3}[0-9]Q~[A-Za-z0-9_~.-]{31,34}",
    r"[MNO][A-Za-z0-9_-]{23,25}\.[A-Za-z0-9_-]{6}\.[A-Za-z0-9_-]{27,38}",
    r"[a-z0-9]{14}\.atlasv1\.[A-Za-z0-9_=-]{60,}",
)

_VENDOR_TOKEN_RE = rx("(^|[^A-Za-z0-9])(" + "|".join(VENDOR_TOKEN_PATTERNS) + ")")

_AUTH_HEADER_RE = rx(
    r"""(?i)((?:^|[^A-Za-z0-9_])(?:proxy-)?authorization\\*["']?\s*[:=]\s*\\*["']?"""
    r"(?:(bearer|basic|token|digest|negotiate|ntlm|apikey|api-key|bot|oauth|sso-key|hawk|aws4-hmac-sha256)\s+)?)"
    r"""([^\s"'\\,;]{6,})"""
)

_AUTH_WORD_RE = rx(r"(?i)authorization|bearer|basic|cookie")

_BEARER_RE = rx(r"((?:^|[^A-Za-z0-9_-])[Bb]earer\s+)([A-Za-z0-9._~+/|-]{12,}={0,2})")

_BASIC_RE = rx(r"((?:^|[^A-Za-z0-9_-])[Bb]asic\s+)([A-Za-z0-9+/]{16,}={0,2})")

_COOKIE_RE = rx(
    r"""(?i)((?:^|[^A-Za-z0-9_-])(?:set-)?cookie\\*["']?\s*[:=]\s*\\*["']?)([^\r\n"'\\]+)"""
)

_COOKIE_ATTRIBUTES = frozenset(
    {
        "path", "domain", "expires", "max-age", "samesite", "secure", "httponly", "priority",
        "version", "comment", "partitioned",
    }
)

_COOKIE_NAME_HINTS = (
    "sess", "sid", "auth", "token", "csrf", "xsrf", "jwt", "login", "remember", "secret", "key",
)


def _scrub_cookie_pairs(value: str) -> Optional[str]:
    changed = False
    parts: List[str] = []
    for part in value.split(";"):
        name, sep, val = part.partition("=")
        if not sep:
            parts.append(part)
            continue
        bare = ascii_lower(name.strip(WS_CHARS))
        val_trim = val.strip(WS_CHARS)
        named = classify_name(bare) != NAME_NONE or any(hint in bare for hint in _COOKIE_NAME_HINTS)
        if (
            bare in _COOKIE_ATTRIBUTES
            or is_non_secret_value(val_trim)
            or not (named or looks_secret(val_trim, 16))
        ):
            parts.append(part)
            continue
        parts.append(name + "=" + PLACEHOLDER_SENSITIVE_FIELD)
        changed = True
    return ";".join(parts) if changed else None


def scrub_tokens(text: str, summary: Summary, longest_run: int) -> str:
    if "eyJ" in text:
        text, hits = scan(text, _JWT_RE, lambda _t, m: splice(m, 1, 2, PLACEHOLDER_JWT))
        summary.hit(CAT_JWT, hits)
    if longest_run >= 14:
        if "AKIA" in text or "ASIA" in text or "ABIA" in text or "ACCA" in text:

            def aws(_t: str, m: Any) -> Any:
                secret = group(m, 2)
                if not (has_digit(secret) and has_upper(secret) and has_lower(secret)):
                    return m.start() + 20
                return splice(m, 1, 2, PLACEHOLDER_API_KEY)

            text, hits = scan(text, _AWS_PAIR_RE, aws)
            summary.hit(CAT_API_KEY, hits)

        def vendor(_t: str, m: Any) -> Any:
            token = group(m, 2)
            generic_sk = token.startswith("sk-") and not token.startswith("sk-ant-")
            if generic_sk and not has_digit(token):
                return None
            return splice(m, 1, 2, PLACEHOLDER_API_KEY)

        text, hits = scan(text, _VENDOR_TOKEN_RE, vendor)
        summary.hit(CAT_API_KEY, hits)
    return text


def scrub_auth_headers(text: str, summary: Summary) -> str:
    if not _AUTH_WORD_RE.search(text):
        return text
    lower = ascii_lower(text)
    if "authorization" in lower:

        def header(_t: str, m: Any) -> Any:
            value = group(m, 3)
            has_scheme = bool(group(m, 2))
            if is_non_secret_value(value) or (not has_scheme and not looks_secret(value, 8)):
                return m.start(3)
            return splice(m, 1, 3, PLACEHOLDER_BEARER_VALUE)

        text, hits = scan(text, _AUTH_HEADER_RE, header)
        summary.hit(CAT_BEARER_TOKEN, hits)
    if "bearer" in lower:

        def bearer(_t: str, m: Any) -> Any:
            token = group(m, 2)
            if not has_digit(token) and not looks_secret(token, 20):
                return m.start(2)
            return splice(m, 1, 2, PLACEHOLDER_BEARER_VALUE)

        text, hits = scan(text, _BEARER_RE, bearer)
        summary.hit(CAT_BEARER_TOKEN, hits)
    if "basic" in lower:

        def basic(_t: str, m: Any) -> Any:
            decoded = decode_base64_text(group(m, 2))
            if decoded is not None and ":" in decoded:
                return splice(m, 1, 2, PLACEHOLDER_BASIC_AUTH)
            return m.start(2)

        text, hits = scan(text, _BASIC_RE, basic)
        summary.hit(CAT_BASIC_AUTH, hits)
    if "cookie" in lower:

        def cookie(_t: str, m: Any) -> Any:
            pairs = _scrub_cookie_pairs(group(m, 2))
            if pairs is None:
                return None
            return group(m, 1) + pairs

        text, hits = scan(text, _COOKIE_RE, cookie)
        summary.hit(CAT_SENSITIVE_FIELD, hits)
    return text


# ---------------------------------------------------------------------------------------------
# name = value
# ---------------------------------------------------------------------------------------------

_KEY_VALUE_RE = rx(
    r"""(^|[^A-Za-z0-9_.-])(\\*["']?)([A-Za-z_][A-Za-z0-9_.-]{0,80})(\\*["']?\s*(?:=>|:=|=|:)\s*)"""
    r"""(?:(\\*")([^"\\\r\n]*)(\\*")|(')([^'\\\r\n]*)(')|([^\s"'<>;,\\]+))"""
)

_NAME_TRIGGER_RE = rx(
    r"(?i)pass|pwd|secret|token|auth|key|cred|sess|sid|cookie|csrf|xsrf|mnemonic|seed|pin|otp|code|sig|jwt|bearer|pat|xprv"
)

_FLAG_RE = rx(r"""((?:^|[\s"'`(\[])(--?[A-Za-z][A-Za-z0-9_-]{1,40})(?:=|\s+)\\*["']?)([^\s"'\\]+)""")

_GAP = r"(?:\s[^\r\n|;&]{0,200}?)?"

_COMMAND_FLAG_SOURCES = (
    r"""((?:^|[^A-Za-z0-9_-])(?:(?:docker|podman|nerdctl|helm|oc|az|skopeo|buildah|crane|oras)\s[^\r\n|;&]{0,80}?login\b|sshpass|twine|mongo[a-z]*|rabbitmqadmin)"""
    + _GAP
    + r"""\s-p\s+\\*["']?)([^\s"'\\]+)""",
    r"""((?:^|[^A-Za-z0-9_-])(?:mysql[a-z]*|mariadb[a-z-]*)"""
    + _GAP
    + r"""\s-p)([^\s"'\\-][^\s"'\\]*)""",
    r"""((?:^|[^A-Za-z0-9_-])(?:redis-cli"""
    + _GAP
    + r"""\s-a|(?:sqlcmd|bcp|osql|zip|unzip)"""
    + _GAP
    + r"""\s-P|ldap[a-z]+"""
    + _GAP
    + r"""\s-w)\s+\\*["']?)([^\s"'\\]+)""",
    r"""((?:^|[^A-Za-z0-9_-])(?:curl|wget|http|https|ab|svn)"""
    + _GAP
    + r"""\s(?:-u|--user|--proxy-user)[ =]+\\*["']?[^\s:"'\\]+:)([^\s"'\\]+)""",
)
_command_flag_res: List[Pattern[str]] = []

_COMMAND_WORD_RE = rx(
    r"login|sshpass|twine|mongo|rabbitmqadmin|mysql|mariadb|redis-cli|sqlcmd|bcp|osql|zip|ldap|curl|wget|http|svn|(?:^|[^A-Za-z0-9_-])ab\s"
)

_PAIR_RE = rx(r"""(["']([A-Za-z_][A-Za-z0-9_.-]{2,60})["']\s*,\s*["'])([^"'\\\r\n]+)(["'])""")

_XML_RE = rx(r"(<([A-Za-z][A-Za-z0-9_.:-]{1,60})>)([^<>\r\n]{1,400})(</)")

_HTML_VALUE_RE = rx(
    r"""(?i)(<[A-Za-z][A-Za-z0-9_.:-]{0,60}\s[^<>]*?(?:value|content)\s*=\s*["'])([^"']+)(["'][^<>]*>)"""
)

_HTML_NAME_RE = rx(r"""(?i)(?:name|property|id|key)\s*=\s*["']?([A-Za-z0-9_.:-]+)""")

# `<property name="connection.password">value</property>`: the name is an attribute.
_XML_NAMED_RE = rx(
    r"""(?i)(<[A-Za-z][A-Za-z0-9_.:-]{0,60}\s[^<>]*?(?:name|key|id)\s*=\s*["']([A-Za-z0-9_.:-]+)["'][^<>]*>)"""
    r"([^<>\r\n]{1,400})(</)"
)

# `name: DB_PASSWORD` on one line and `value: ...` on the next, as container manifests write it.
_NAME_VALUE_LINES_RE = rx(
    r"""((?:^|[^A-Za-z0-9_])name\\*["']?\s*:\s*\\*["']?([A-Za-z_][A-Za-z0-9_.-]{2,80})\\*["']?\s*(?:\\n|[\r\n,])\s*"""
    r"""\\*["']?value\\*["']?\s*:\s*\\*["']?)([^\s"'\\,}]+)"""
)

_HTML_PASSWORD_TYPE_RE = rx(r"""(?i)type\s*=\s*["']?password""")

_PROSE_RE = rx(
    r"(?i)((?:^|[^A-Za-z0-9_])(?:password|passwd|passphrase|passcode|pwd|pin|secret|token|api key|apikey)"
    r"""\s+(?:is|was|to|as)\s+\\*["'`]?)([^\s"'`\\,;]{6,})"""
)

# In `a=1&b=2` the `&` ends the value. In `PASS=Tr0ub&dor` it is part of the password.
_NEXT_PARAM_RE = rx(r"&[A-Za-z_][A-Za-z0-9_.\[\]-]*=")

# `auth=("user", "password")`, `HTTPBasicAuth("user", "password")`, `.login("user", "password")`.
_CALL_PAIR_RE = rx(
    r"""((?:auth\s*=\s*\(|[Bb]asic_?[Aa]uth\(|\.login\(|\.authenticate\()\s*["'][^"'\r\n]{0,80}["']\s*,\s*["'])"""
    r"""([^"'\\\r\n]+)(["'])"""
)

# A secret word, a space, then one long random string: `aws_secret_access_key wJalr...`.
_SPACED_LABEL_RE = rx(
    r"(?i)((?:^|[^A-Za-z0-9])(?:[A-Za-z0-9_-]{0,40}[_-])?"
    r"(?:password|passwd|passphrase|secret|token|api[ _-]?key|access[ _-]?key|secret[ _-]?key|private[ _-]?key|credential)s?"
    r"""\s+\\*["'`]?)([A-Za-z0-9+/_=.~%-]{20,})"""
)

# `INSERT INTO users (login, password) VALUES (`: the column list names each value that follows.
_SQL_INSERT_RE = rx(
    r"""(?i)insert\s+into\s+[A-Za-z0-9_."`\[\]]+\s*\(([^()]{1,800})\)\s*values\s*\("""
)

_DOTTED_IDENT_RE = rx(r"^[A-Za-z_][A-Za-z_]*(?:\.[A-Za-z_][A-Za-z_]*)+$")

_TYPE_WORDS = frozenset(
    {
        "string", "str", "int", "integer", "bool", "boolean", "number", "object", "any", "text",
        "varchar", "char", "bytes", "secretstr",
    }
)

_PASSWORD_WORDS = ("password", "passwd", "pwd", "passphrase")

_IDENT_RE = rx(r"[A-Za-z_]*$")


def _command_flag_patterns() -> List[Pattern[str]]:
    # Compiled on first use: the `\b` in the first pattern needs the word-character table.
    if not _command_flag_res:
        _command_flag_res.extend(rx(source) for source in _COMMAND_FLAG_SOURCES)
    return _command_flag_res


def _is_code_reference(key: str, value: str) -> bool:
    """Says whether an unquoted value under a secret-sounding name is code that refers to the
    secret, not the secret itself (`password=password`, `token = self.token`, `secret: str`)."""
    if "(" in value or "[" in value or "{" in value:
        return True
    lower = ascii_lower(value)
    if lower == ascii_lower(key) or lower in _TYPE_WORDS:
        return True
    if _DOTTED_IDENT_RE.match(value):
        return True
    return _IDENT_RE.match(value) is not None and classify_name(value) != NAME_NONE


def _ends_with_password_word(key: str) -> bool:
    return ascii_lower(key).endswith(_PASSWORD_WORDS)


def _strip_trailing_punctuation(value: str) -> str:
    return value.rstrip(")]}.:&")


def _bare_value_is_secret(key: str, name_class: int, value: str) -> bool:
    if name_class != NAME_STRONG:
        return value_is_secret_for(name_class, value)
    return (
        len(value) >= 3
        and not is_non_secret_value(value)
        and not _is_code_reference(key, value)
        and not (is_path_like(value) and not _ends_with_password_word(key))
    )


def _placeholder_for(key: str, value: str) -> str:
    hexed = value[2:] if value.startswith("0x") else value
    if len(hexed) == 64 and all_hex(hexed) and is_private_key_name(key):
        return PLACEHOLDER_EVM_PRIVKEY
    return PLACEHOLDER_SENSITIVE_FIELD


def _decide_key_value(text: str, m: Any) -> Any:
    key = group(m, 3)
    # Look again from the last character of the separator, so that it can stand in front of the
    # next name: in `$env:API_TOKEN = "..."` the value of `env` is itself a name.
    resume = max(m.end(4) - 1, 0)
    if not _NAME_TRIGGER_RE.search(key):
        return resume
    name_class = classify_name(key)
    if name_class == NAME_NONE:
        return resume
    flat = ascii_lower(key).replace("-", "").replace("_", "")
    if flat == "cookie" or flat == "setcookie" or flat.endswith("authorization"):
        return resume
    head = group(m, 1) + group(m, 2) + key + group(m, 4)
    for opened, content, close in ((5, 6, 7), (8, 9, 10)):
        if m.start(opened) != -1:
            value = group(m, content)
            if not name_decides(name_class, value):
                return resume
            return head + group(m, opened) + _placeholder_for(key, value) + group(m, close)
    raw = group(m, 11)
    cut_tail = ""
    next_param = _NEXT_PARAM_RE.search(raw)
    if next_param is not None:
        cut_tail = raw[next_param.start() :]
        raw = raw[: next_param.start()]
    value = _strip_trailing_punctuation(raw)
    if not _bare_value_is_secret(key, name_class, value):
        return resume
    if name_class == NAME_STRONG and ":" in group(m, 4) and all_alpha(value):
        # `Password: Enter your password` is a sentence, not a setting.
        end = m.end()
        if len(text) >= end + 2 and text[end] == " " and "a" <= ascii_lower(text[end + 1]) <= "z":
            return resume
    rebuilt = head + _placeholder_for(key, value) + raw[len(value) :]
    if cut_tail:
        # Hand the next parameter back so it is looked at as a pair of its own.
        return (rebuilt, len(cut_tail))
    return rebuilt


def _decide_flag(_t: str, m: Any) -> Any:
    flag = group(m, 2)
    resume = m.end(2) if m.start(2) != -1 else m.start()
    name = flag.lstrip("-")
    if not _NAME_TRIGGER_RE.search(name):
        return resume
    name_class = classify_name(name)
    value = group(m, 3)
    if (
        name_class == NAME_NONE
        or value.startswith("-")
        or not _bare_value_is_secret(name, name_class, value)
    ):
        return resume
    return splice(m, 1, 3, _placeholder_for(name, value))


def _sql_value(text: str, at: int) -> Optional[Tuple[int, int, int]]:
    """Reads one SQL value starting at `at`: a quoted string (`''` and `\\'` stay inside it) or a
    bare word. Returns where the value's content starts and ends, and where the value ends."""
    size = len(text)
    i = at
    while i < size and text[i] in ASCII_WS:
        i += 1
    if i >= size:
        return None
    quote = text[i]
    if quote == "'" or quote == '"':
        start = i + 1
        j = start
        while j < size:
            ch = text[j]
            if ch == "\\":
                j += 2
                continue
            if ch == quote:
                if j + 1 < size and text[j + 1] == quote:
                    j += 2
                    continue
                return start, j, j + 1
            if ch == "\n":
                return None
            j += 1
        return None
    j = i
    while j < size and text[j] not in ",)" and text[j] not in ASCII_WS:
        j += 1
    return i, j, j


def _scrub_sql_inserts(text: str) -> Tuple[str, int]:
    """`INSERT INTO users (login, password) VALUES ('jsmith', '...')`: each value is judged by
    the name of its column. Only the first row of values is read."""
    out: List[str] = []
    last = 0
    hits = 0
    size = len(text)
    for caps in _SQL_INSERT_RE.finditer(text):
        if caps.start() < last:
            continue
        columns = [c.strip(WS_CHARS).strip('"`[]') for c in group(caps, 1).split(",")]
        classes = [classify_name(c) for c in columns]
        if all(c == NAME_NONE for c in classes):
            continue
        at = caps.end()
        for name_class in classes:
            found = _sql_value(text, at)
            if found is None:
                break
            start, end, after = found
            value = text[start:end]
            if name_class == NAME_NONE:
                secret = False
            elif name_class == NAME_STRONG:
                secret = (
                    bool(value) and not is_non_secret_value(value) and ascii_lower(value) != "null"
                )
            else:
                secret = value_is_secret_for(name_class, value)
            if secret:
                out.append(text[last:start])
                out.append(PLACEHOLDER_SENSITIVE_FIELD)
                last = end
                hits += 1
            at = after
            while at < size and text[at] in ASCII_WS:
                at += 1
            if at >= size or text[at] != ",":
                break
            at += 1
    if last == 0:
        return text, hits
    out.append(text[last:])
    return "".join(out), hits


def _decide_pair(_t: str, m: Any) -> Any:
    if name_decides(classify_name(group(m, 2)), group(m, 3)):
        return splice(m, 1, 3, PLACEHOLDER_SENSITIVE_FIELD)
    return m.end(2) + 1


def _decide_markup(_t: str, m: Any) -> Any:
    if name_decides(classify_name(group(m, 2)), group(m, 3).strip(WS_CHARS)):
        return splice(m, 1, 3, PLACEHOLDER_SENSITIVE_FIELD)
    return m.end(1)


def _decide_name_value_lines(_t: str, m: Any) -> Any:
    if name_decides(classify_name(group(m, 2)), group(m, 3)):
        return splice(m, 1, 3, PLACEHOLDER_SENSITIVE_FIELD)
    return m.end(2)


def _decide_html_value(_t: str, m: Any) -> Any:
    value = group(m, 2)
    tag = group(m, 1) + group(m, 3)
    secret = bool(_HTML_PASSWORD_TYPE_RE.search(tag)) and not is_non_secret_value(value)
    for name in _HTML_NAME_RE.finditer(tag):
        secret = secret or value_is_secret_for(classify_name(group(name, 1)), value)
    if not secret:
        return None
    return splice(m, 1, 2, PLACEHOLDER_SENSITIVE_FIELD)


def _decide_spaced_label(_t: str, m: Any) -> Any:
    raw = group(m, 2)
    value = _strip_trailing_punctuation(raw)
    if not is_opaque(value):
        return m.start(2)
    return group(m, 1) + PLACEHOLDER_SENSITIVE_FIELD + raw[len(value) :]


def _decide_prose(_t: str, m: Any) -> Any:
    raw = group(m, 2)
    value = _strip_trailing_punctuation(raw)
    if not looks_secret(value, 6):
        return m.start(2)
    return group(m, 1) + PLACEHOLDER_SENSITIVE_FIELD + raw[len(value) :]


def _decide_command_flag(_t: str, m: Any) -> Any:
    value = group(m, 2)
    if value.startswith("-") or is_non_secret_value(value):
        return None
    return splice(m, 1, 2, PLACEHOLDER_SENSITIVE_FIELD)


def _decide_call_pair(_t: str, m: Any) -> Any:
    if is_non_secret_value(group(m, 2)):
        return None
    return splice(m, 1, 2, PLACEHOLDER_SENSITIVE_FIELD)


def scrub_named_values(text: str, summary: Summary) -> str:
    hits = 0
    if ("INSERT" in text or "insert" in text or "Insert" in text) and "(" in text:
        text, n = _scrub_sql_inserts(text)
        hits += n
    dashed = " -" in text or text.startswith("-")
    if dashed and _COMMAND_WORD_RE.search(text):
        for pattern in _command_flag_patterns():
            text, n = scan(text, pattern, _decide_command_flag)
            hits += n
    if not _NAME_TRIGGER_RE.search(text):
        summary.hit(CAT_SENSITIVE_FIELD, hits)
        return text
    if "=" in text or ":" in text:
        text, n = scan(text, _KEY_VALUE_RE, _decide_key_value)
        hits += n
    if dashed:
        text, n = scan(text, _FLAG_RE, _decide_flag)
        hits += n
    if "," in text and ('"' in text or "'" in text):
        text, n = scan(text, _PAIR_RE, _decide_pair)
        hits += n
    if "(" in text and "," in text:
        text, n = scan(text, _CALL_PAIR_RE, _decide_call_pair)
        hits += n
    text, n = scan(text, _SPACED_LABEL_RE, _decide_spaced_label)
    hits += n
    if "</" in text:
        text, n = scan(text, _XML_RE, _decide_markup)
        hits += n
    if "</" in text and "=" in text:
        text, n = scan(text, _XML_NAMED_RE, _decide_markup)
        hits += n
    if "value" in text and "name" in text:
        text, n = scan(text, _NAME_VALUE_LINES_RE, _decide_name_value_lines)
        hits += n
    if "<" in text and (
        "alue" in text or "ontent" in text or "ALUE" in text or "ONTENT" in text
    ):
        text, n = scan(text, _HTML_VALUE_RE, _decide_html_value)
        hits += n
    if " is " in text or " was " in text or " to " in text or " as " in text:
        text, n = scan(text, _PROSE_RE, _decide_prose)
        hits += n
    summary.hit(CAT_SENSITIVE_FIELD, hits)
    return text


# ---------------------------------------------------------------------------------------------
# Wallet keys
# ---------------------------------------------------------------------------------------------

_LABELLED_HEX_RE = rx(
    r"(?i)((?:^|[^A-Za-z0-9])(?:private[ _-]?key|priv[ _-]?key|privkey|secret[ _-]?key|signing[ _-]?key"
    r"|signer[ _-]?key|wallet[ _-]?key|deployer[ _-]?key|keypair(?:[ _-]?hex)?|seed(?:[ _-]?hex)?|secret|pk)"
    r"""\\*["']?\s*(?:[:=]|=>)?\s*\\*["']?(?:0x)?)([0-9a-f]{128}|[0-9a-f]{64})($|[^0-9a-z])"""
)

_EVM_KEY_RE = rx(r"(^|[^A-Za-z0-9])(0[xX][0-9a-fA-F]{64})($|[^0-9A-Za-z])")

_HASH_CONTEXT_RE = rx(
    r"tx|transaction|hash|block|receipt|topic|root|digest|keccak|sha3|sha256|commit|checksum|proof|leaf|salt|bytes32"
)

_KEY_CONTEXT_RE = rx(r"key|secret|priv|signer|seed|mnemonic|pk[^a-z]|(?:^|[^a-z])(?:with|using|via)[^a-z0-9]*$")

_HD_KEY_RE = rx(r"(^|[^A-Za-z0-9])([xyzYZtuvUV]prv[1-9A-HJ-NP-Za-km-z]{90,115})")

_WIF_RE = rx(
    r"(^|[^A-Za-z0-9+/_-])(5[HJK][1-9A-HJ-NP-Za-km-z]{49}|[KL][1-9A-HJ-NP-Za-km-z]{51})($|[^A-Za-z0-9+/=_-])"
)

_LINE_BREAKS = ("\n", "\r")


def _same_line_before(text: str, at: int, width: int) -> str:
    window = window_before(text, at, width)
    cut = max(window.rfind("\n"), window.rfind("\r"))
    return ascii_lower(window[cut + 1 :])


def _same_line_after(text: str, at: int, width: int) -> str:
    window = window_after(text, at, width)
    for idx, ch in enumerate(window):
        if ch in _LINE_BREAKS:
            window = window[:idx]
            break
    return ascii_lower(window)


def _is_hash_context(text: str, start: int, end: int) -> bool:
    """Says whether the words around a `0x` + 64 hex value say it is a public hash."""
    before = _same_line_before(text, start, 48)
    if _KEY_CONTEXT_RE.search(before):
        return False
    return bool(
        _HASH_CONTEXT_RE.search(before) or _HASH_CONTEXT_RE.search(_same_line_after(text, end, 32))
    )


def _decide_evm(text: str, m: Any) -> Any:
    if _is_hash_context(text, m.start(2), m.end(2)):
        return m.end(2)
    return splice(m, 1, 2, PLACEHOLDER_EVM_PRIVKEY)


def scrub_wallet_keys(
    text: str,
    summary: Summary,
    evm: bool,
    allow_public_hash: bool,
    wif: bool,
    longest_run: int,
) -> str:
    if longest_run < 51:
        return text
    if evm:
        text, hits = scan(
            text, _LABELLED_HEX_RE, lambda _t, m: splice(m, 1, 2, PLACEHOLDER_EVM_PRIVKEY)
        )
        summary.hit(CAT_EVM_PRIVKEY, hits)
        if not allow_public_hash and ("0x" in text or "0X" in text):
            text, hits = scan(text, _EVM_KEY_RE, _decide_evm)
            summary.hit(CAT_EVM_PRIVKEY, hits)
    if wif:
        if "prv" in text:
            text, hits = scan(
                text, _HD_KEY_RE, lambda _t, m: splice(m, 1, 2, PLACEHOLDER_HD_WALLET_KEY)
            )
            summary.hit(CAT_HD_WALLET_KEY, hits)
        text, hits = scan(text, _WIF_RE, lambda _t, m: splice(m, 1, 2, PLACEHOLDER_BTC_WIF_KEY))
        summary.hit(CAT_BTC_WIF_KEY, hits)
    return text
