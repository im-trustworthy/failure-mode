//! Free-text rules for credentials: key blocks, vendor tokens, headers, cookies, `name = value`
//! pairs, command-line flags and wallet keys.
//!
//! Every pattern here uses plain ASCII classes and no look-around, so the TypeScript and Python
//! SDKs can run the same patterns and give the same output (`tests/fixtures/redaction_parity.json`).
//!
//! Vendor token shapes follow the gitleaks default rule set (`config/gitleaks.toml`). The `xai-`,
//! `gsk_` and `r8_` prefixes have no rule there and follow the vendors' published key formats.

use fm_core::RedactionSummary;
use once_cell::sync::Lazy;
use regex::{Captures, Regex};

use crate::detectors::{
    record_hit, CAT_API_KEY, CAT_BEARER_TOKEN, CAT_BTC_WIF_KEY, CAT_EVM_PRIVKEY, CAT_JWT,
    CAT_PEM_PRIVKEY, CAT_SENSITIVE_FIELD, CAT_URL_CREDENTIALS, PLACEHOLDER_API_KEY,
    PLACEHOLDER_BTC_WIF_KEY, PLACEHOLDER_EVM_PRIVKEY, PLACEHOLDER_JWT, PLACEHOLDER_PEM_PRIVKEY,
    PLACEHOLDER_SENSITIVE_FIELD, PLACEHOLDER_URL_CREDENTIALS,
};
use crate::encoded::decode_base64_text;
use crate::names::{
    classify_name, is_non_secret_value, is_path_like, is_private_key_name, looks_secret,
    value_is_secret_for, NameClass,
};

pub const PLACEHOLDER_BEARER_VALUE: &str = "[REDACTED:BEARER_TOKEN]";
pub const PLACEHOLDER_BASIC_AUTH: &str = "[REDACTED:BASIC_AUTH]";
pub const PLACEHOLDER_HD_WALLET_KEY: &str = "[REDACTED:HD_WALLET_KEY]";
pub const CAT_BASIC_AUTH: &str = "BASIC_AUTH";
pub const CAT_HD_WALLET_KEY: &str = "HD_WALLET_KEY";

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("valid built-in pattern")
}

/// What to do with one match found by [`scan`].
pub enum Step {
    /// Replace the whole match with this text.
    Replace(String),
    /// Replace the match except its last `n` bytes, and look again from there.
    ReplacePrefix(String, usize),
    /// Leave the match alone and look again from this byte offset.
    Resume(usize),
    /// Leave the match alone and look again after it.
    Skip,
}

/// Walks every match of `re` in `input` and lets `decide` rewrite it.
pub fn scan(
    input: String,
    re: &Regex,
    mut decide: impl FnMut(&str, &Captures) -> Step,
) -> (String, u32) {
    let mut out: Option<String> = None;
    let mut last = 0usize;
    let mut pos = 0usize;
    let mut hits = 0u32;
    while pos <= input.len() {
        let Some(caps) = re.captures_at(&input, pos) else {
            break;
        };
        let m = caps.get(0).expect("group 0 always exists");
        let mut next = match decide(&input, &caps) {
            Step::Replace(rep) => {
                let buf = out.get_or_insert_with(|| String::with_capacity(input.len()));
                buf.push_str(&input[last..m.start()]);
                buf.push_str(&rep);
                last = m.end();
                hits += 1;
                m.end()
            }
            Step::ReplacePrefix(rep, keep) => {
                let buf = out.get_or_insert_with(|| String::with_capacity(input.len()));
                buf.push_str(&input[last..m.start()]);
                buf.push_str(&rep);
                last = m.end() - keep;
                hits += 1;
                last
            }
            Step::Resume(at) => at.max(m.start() + 1),
            Step::Skip => m.end(),
        };
        if next <= pos {
            next = pos + 1;
        }
        while next < input.len() && !input.is_char_boundary(next) {
            next += 1;
        }
        pos = next;
    }
    match out {
        Some(mut buf) => {
            buf.push_str(&input[last..]);
            (buf, hits)
        }
        None => (input, 0),
    }
}

fn group<'a>(caps: &'a Captures, idx: usize) -> &'a str {
    caps.get(idx).map_or("", |m| m.as_str())
}

/// Rebuilds a match as `prefix + placeholder + whatever followed the secret`.
fn splice(caps: &Captures, prefix: usize, secret: usize, placeholder: &str) -> String {
    let whole = group(caps, 0);
    let head = group(caps, prefix);
    let tail_at = head.len() + group(caps, secret).len();
    format!("{head}{placeholder}{}", &whole[tail_at..])
}

// ---------------------------------------------------------------------------------------------
// Private key blocks
// ---------------------------------------------------------------------------------------------

static PEM_FULL_RE: Lazy<Regex> = Lazy::new(|| {
    re(r"-----BEGIN [A-Z0-9 -]*PRIVATE KEY[A-Z0-9 ]*-----[\s\S]*?-----END [A-Z0-9 -]*PRIVATE KEY[A-Z0-9 ]*-{0,5}")
});

/// A key block that has lost its END line: the BEGIN line, optional headers, then every line that
/// is still key material.
static PEM_OPEN_RE: Lazy<Regex> = Lazy::new(|| {
    re(concat!(
        r"-----BEGIN [A-Z0-9 -]*PRIVATE KEY[A-Z0-9 ]*-----",
        r"(?:(?:\\[nr]|[ \t\r\n>|])*[A-Za-z][A-Za-z-]{2,20}: [^\r\n\\]{1,80})*",
        r"(?:(?:\\[nr]|[ \t\r\n>|])*[A-Za-z0-9+/=]{16,})*",
        r"(?:(?:\\[nr]|[ \t\r\n>|])+[A-Za-z0-9+/]{1,15}={0,2})?",
    ))
});

static PEM_END_RE: Lazy<Regex> =
    Lazy::new(|| re(r"-----END [A-Z0-9 -]*PRIVATE KEY[A-Z0-9 ]*-{0,5}"));

static PUTTY_RE: Lazy<Regex> =
    Lazy::new(|| re(r"(Private-Lines: [0-9]+)((?:(?:\\[nr]|[\r\n])+[A-Za-z0-9+/=]{4,})+)"));

fn is_base64_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'+' || b == b'/' || b == b'='
}

/// Walks back from an END line over the key lines above it. Returns where the key material starts.
fn pem_tail_start(bytes: &[u8], end_marker: usize) -> usize {
    let mut start = end_marker;
    let mut p = end_marker;
    loop {
        let mut q = p;
        loop {
            if q >= 2 && bytes[q - 2] == b'\\' && (bytes[q - 1] == b'n' || bytes[q - 1] == b'r') {
                q -= 2;
            } else if q >= 1 && matches!(bytes[q - 1], b' ' | b'\t' | b'\r' | b'\n' | b'>' | b'|') {
                q -= 1;
            } else {
                break;
            }
        }
        let line_end = q;
        while q >= 1 && is_base64_byte(bytes[q - 1]) {
            q -= 1;
        }
        if line_end - q < 16 {
            return start;
        }
        start = q;
        p = q;
    }
}

pub fn scrub_key_blocks(mut text: String, summary: &mut RedactionSummary) -> String {
    if text.contains("PRIVATE KEY") {
        let mut hits = 0u32;
        for pattern in [&*PEM_FULL_RE, &*PEM_OPEN_RE] {
            let (next, n) = scan(text, pattern, |_, _| Step::Replace(PLACEHOLDER_PEM_PRIVKEY.to_string()));
            text = next;
            hits += n;
        }
        if text.contains("-----END ") {
            let mut spans: Vec<(usize, usize)> = Vec::new();
            for m in PEM_END_RE.find_iter(&text) {
                let floor = spans.last().map_or(0, |s| s.1);
                let start = pem_tail_start(text.as_bytes(), m.start()).max(floor);
                spans.push((start, m.end()));
            }
            if !spans.is_empty() {
                let mut out = String::with_capacity(text.len());
                let mut cursor = 0usize;
                for (start, end) in &spans {
                    out.push_str(&text[cursor..*start]);
                    out.push_str(PLACEHOLDER_PEM_PRIVKEY);
                    cursor = *end;
                }
                out.push_str(&text[cursor..]);
                hits += spans.len() as u32;
                text = out;
            }
        }
        record_hit(summary, CAT_PEM_PRIVKEY, hits);
    }
    if text.contains("Private-Lines: ") {
        let (next, hits) = scan(text, &PUTTY_RE, |_, caps| {
            Step::Replace(format!("{} {PLACEHOLDER_PEM_PRIVKEY}", group(caps, 1)))
        });
        text = next;
        record_hit(summary, CAT_PEM_PRIVKEY, hits);
    }
    text
}

// ---------------------------------------------------------------------------------------------
// URLs
// ---------------------------------------------------------------------------------------------

static URL_CREDS_RE: Lazy<Regex> = Lazy::new(|| {
    re(r#"(?i)(^|[^A-Za-z0-9+.-])([a-z][a-z0-9+.-]{1,30}://)([^/\s?#@"<>']*:[^/\s?#@"<>']+|[^/\s:?#@"<>']{20,})(@)"#)
});

static RPC_URL_RE: Lazy<Regex> = Lazy::new(|| {
    re(r#"(?i)((?:https?|wss?)://(?:[^/\s@]+@)?[a-z0-9.-]*(?:alchemy\.com/v2/|infura\.io/(?:ws/)?v3/|quiknode\.pro/))([^\s/"'?#&<>),;}]+)"#)
});

static LEGACY_QUERY_RE: Lazy<Regex> = Lazy::new(|| {
    re(r#"(?i)([?&](?:api[_-]?key|apikey|token|secret)=)([^&\s"'<>#)]+)"#)
});

/// `?sig=` and `&X-Amz-Signature=`: a signature in a URL lets anyone who has the URL use it.
static SIGNED_QUERY_RE: Lazy<Regex> = Lazy::new(|| {
    re(r#"(?i)([?&](?:[A-Za-z0-9_.-]{0,40}[_.-])?(?:sig|signature)=)([^&\s"'<>#)]{16,})"#)
});

static WEBHOOK_RE: Lazy<Regex> = Lazy::new(|| {
    re(concat!(
        r"(?i)https://(?:hooks\.slack\.com/(?:services|workflows|triggers)/[A-Za-z0-9/_-]{20,}",
        r"|(?:[a-z]+\.)?discord(?:app)?\.com/api/webhooks/[0-9]+/[A-Za-z0-9_-]+",
        r#"|[a-z0-9.-]*webhook\.office\.com/[^\s"'<>]+)"#,
    ))
});

static PATH_TOKEN_RE: Lazy<Regex> = Lazy::new(|| {
    re(concat!(
        r"(?i)(/(?:reset[-_]?password|password[-_]?reset|reset|verify(?:[-_]email)?|confirm(?:ation)?",
        r"|activate|activation|invite|invitation|magic(?:[-_]?link)?|unsubscribe|recover|share|token)/)",
        r"([A-Za-z0-9_~.=-]{20,})",
    ))
});

pub fn scrub_urls(
    mut text: String,
    summary: &mut RedactionSummary,
    rpc_key_category: &str,
    rpc_placeholder: &str,
    longest_run: usize,
) -> String {
    if text.contains("://") {
        if text.contains('@') {
            let (next, hits) = scan(text, &URL_CREDS_RE, |_, caps| {
                let creds = group(caps, 3);
                if creds.contains("[REDACTED:") || (!creds.contains(':') && !looks_secret(creds, 20)) {
                    return Step::Resume(caps.get(3).map_or(0, |m| m.start()));
                }
                Step::Replace(format!(
                    "{}{}{PLACEHOLDER_URL_CREDENTIALS}@",
                    group(caps, 1),
                    group(caps, 2)
                ))
            });
            text = next;
            record_hit(summary, CAT_URL_CREDENTIALS, hits);
        }
        let (next, hits) = scan(text, &RPC_URL_RE, |_, caps| {
            if group(caps, 2).contains("[REDACTED:") {
                return Step::Skip;
            }
            Step::Replace(splice(caps, 1, 2, rpc_placeholder))
        });
        text = next;
        record_hit(summary, rpc_key_category, hits);
        if text.contains("https://") {
            let (next, hits) =
                scan(text, &WEBHOOK_RE, |_, _| Step::Replace(PLACEHOLDER_API_KEY.to_string()));
            text = next;
            record_hit(summary, CAT_API_KEY, hits);
        }
    }
    if text.contains('=') && (text.contains('?') || text.contains('&')) {
        let (next, hits) = scan(text, &LEGACY_QUERY_RE, |_, caps| {
            if is_non_secret_value(group(caps, 2)) {
                return Step::Skip;
            }
            Step::Replace(splice(caps, 1, 2, rpc_placeholder))
        });
        text = next;
        record_hit(summary, rpc_key_category, hits);
        let (next, hits) = scan(text, &SIGNED_QUERY_RE, |_, caps| {
            if is_non_secret_value(group(caps, 2)) {
                return Step::Skip;
            }
            Step::Replace(splice(caps, 1, 2, PLACEHOLDER_SENSITIVE_FIELD))
        });
        text = next;
        record_hit(summary, CAT_SENSITIVE_FIELD, hits);
    }
    if longest_run >= 20 && text.contains('/') {
        let (next, hits) = scan(text, &PATH_TOKEN_RE, |_, caps| {
            let token = group(caps, 2);
            if token.starts_with("0x") || !looks_secret(token, 20) {
                return Step::Skip;
            }
            Step::Replace(splice(caps, 1, 2, PLACEHOLDER_SENSITIVE_FIELD))
        });
        text = next;
        record_hit(summary, CAT_SENSITIVE_FIELD, hits);
    }
    text
}

// ---------------------------------------------------------------------------------------------
// Tokens
// ---------------------------------------------------------------------------------------------

// A signed JWT, an unsigned one (`alg: none`, with an empty or short last part, however
// short its payload), and the five-part encrypted form. Both of the first two parts start
// with `eyJ`, the base64 of `{"`, which ordinary text does not do.
static JWT_RE: Lazy<Regex> = Lazy::new(|| {
    re(concat!(
        r"(^|[^A-Za-z0-9_-])(eyJ[A-Za-z0-9_-]{8,}\.",
        r"(?:eyJ[A-Za-z0-9_-]{8,}(?:\.[A-Za-z0-9_-]*)?",
        r"|eyJ[A-Za-z0-9_-]{2,}\.[A-Za-z0-9_-]*",
        r"|[A-Za-z0-9_-]*\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+))",
    ))
});

static AWS_PAIR_RE: Lazy<Regex> = Lazy::new(|| {
    re(r"((?:AKIA|ASIA|ABIA|ACCA)[A-Z0-9]{16}[^A-Za-z0-9/+=](?:[\s\S]{0,200}?[^A-Za-z0-9/+=])?)([A-Za-z0-9/+]{40})($|[^A-Za-z0-9/+=])")
});

/// Vendor token shapes. Order matters: a longer, more specific prefix comes before a shorter one.
pub const VENDOR_TOKEN_PATTERNS: &[&str] = &[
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
];

static VENDOR_TOKEN_RE: Lazy<Regex> = Lazy::new(|| {
    re(&format!("(^|[^A-Za-z0-9])({})", VENDOR_TOKEN_PATTERNS.join("|")))
});

static AUTH_HEADER_RE: Lazy<Regex> = Lazy::new(|| {
    re(concat!(
        r#"(?i)((?:^|[^A-Za-z0-9_])(?:proxy-)?authorization\\*["']?\s*[:=]\s*\\*["']?"#,
        r"(?:(bearer|basic|token|digest|negotiate|ntlm|apikey|api-key|bot|oauth|sso-key|hawk|aws4-hmac-sha256)\s+)?)",
        r#"([^\s"'\\,;]{6,})"#,
    ))
});

static AUTH_WORD_RE: Lazy<Regex> =
    Lazy::new(|| re(r"(?i)authorization|bearer|basic|cookie"));

static BEARER_RE: Lazy<Regex> =
    Lazy::new(|| re(r"((?:^|[^A-Za-z0-9_-])[Bb]earer\s+)([A-Za-z0-9._~+/|-]{12,}={0,2})"));

static BASIC_RE: Lazy<Regex> =
    Lazy::new(|| re(r"((?:^|[^A-Za-z0-9_-])[Bb]asic\s+)([A-Za-z0-9+/]{16,}={0,2})"));

static COOKIE_RE: Lazy<Regex> = Lazy::new(|| {
    re(r#"(?i)((?:^|[^A-Za-z0-9_-])(?:set-)?cookie\\*["']?\s*[:=]\s*\\*["']?)([^\r\n"'\\]+)"#)
});

const COOKIE_ATTRIBUTES: &[&str] = &[
    "path", "domain", "expires", "max-age", "samesite", "secure", "httponly", "priority", "version",
    "comment", "partitioned",
];

const COOKIE_NAME_HINTS: &[&str] = &[
    "sess", "sid", "auth", "token", "csrf", "xsrf", "jwt", "login", "remember", "secret", "key",
];

fn scrub_cookie_pairs(value: &str) -> Option<String> {
    let mut changed = false;
    let mut parts: Vec<String> = Vec::new();
    for part in value.split(';') {
        let Some((name, val)) = part.split_once('=') else {
            parts.push(part.to_string());
            continue;
        };
        let bare = name.trim().to_ascii_lowercase();
        let val_trim = val.trim();
        let named = classify_name(&bare) != NameClass::None
            || COOKIE_NAME_HINTS.iter().any(|hint| bare.contains(hint));
        if COOKIE_ATTRIBUTES.contains(&bare.as_str())
            || is_non_secret_value(val_trim)
            || !(named || looks_secret(val_trim, 16))
        {
            parts.push(part.to_string());
            continue;
        }
        parts.push(format!("{name}={PLACEHOLDER_SENSITIVE_FIELD}"));
        changed = true;
    }
    changed.then(|| parts.join(";"))
}

pub fn scrub_tokens(mut text: String, summary: &mut RedactionSummary, longest_run: usize) -> String {
    if text.contains("eyJ") {
        let (next, hits) =
            scan(text, &JWT_RE, |_, caps| Step::Replace(splice(caps, 1, 2, PLACEHOLDER_JWT)));
        text = next;
        record_hit(summary, CAT_JWT, hits);
    }
    if longest_run >= 14 {
        if text.contains("AKIA") || text.contains("ASIA") || text.contains("ABIA") || text.contains("ACCA") {
            let (next, hits) = scan(text, &AWS_PAIR_RE, |_, caps| {
                let secret = group(caps, 2);
                let mixed = secret.bytes().any(|b| b.is_ascii_digit())
                    && secret.bytes().any(|b| b.is_ascii_uppercase())
                    && secret.bytes().any(|b| b.is_ascii_lowercase());
                if !mixed {
                    return Step::Resume(caps.get(0).map_or(0, |m| m.start()) + 20);
                }
                Step::Replace(splice(caps, 1, 2, PLACEHOLDER_API_KEY))
            });
            text = next;
            record_hit(summary, CAT_API_KEY, hits);
        }
        let (next, hits) = scan(text, &VENDOR_TOKEN_RE, |_, caps| {
            let token = group(caps, 2);
            let generic_sk = token.starts_with("sk-") && !token.starts_with("sk-ant-");
            if generic_sk && !token.bytes().any(|b| b.is_ascii_digit()) {
                return Step::Skip;
            }
            Step::Replace(splice(caps, 1, 2, PLACEHOLDER_API_KEY))
        });
        text = next;
        record_hit(summary, CAT_API_KEY, hits);
    }
    text
}

pub fn scrub_auth_headers(mut text: String, summary: &mut RedactionSummary) -> String {
    if !AUTH_WORD_RE.is_match(&text) {
        return text;
    }
    let lower = text.to_ascii_lowercase();
    let lower_has = |_: &str, needle: &str| lower.contains(needle);
    if lower_has(&text, "authorization") {
        let (next, hits) = scan(text, &AUTH_HEADER_RE, |_, caps| {
            let value = group(caps, 3);
            let has_scheme = !group(caps, 2).is_empty();
            if is_non_secret_value(value) || (!has_scheme && !looks_secret(value, 8)) {
                return Step::Resume(caps.get(3).map_or(0, |m| m.start()));
            }
            Step::Replace(splice(caps, 1, 3, PLACEHOLDER_BEARER_VALUE))
        });
        text = next;
        record_hit(summary, CAT_BEARER_TOKEN, hits);
    }
    if lower_has(&text, "bearer") {
        let (next, hits) = scan(text, &BEARER_RE, |_, caps| {
            let token = group(caps, 2);
            let has_digit = token.bytes().any(|b| b.is_ascii_digit());
            if !has_digit && !looks_secret(token, 20) {
                return Step::Resume(caps.get(2).map_or(0, |m| m.start()));
            }
            Step::Replace(splice(caps, 1, 2, PLACEHOLDER_BEARER_VALUE))
        });
        text = next;
        record_hit(summary, CAT_BEARER_TOKEN, hits);
    }
    if lower_has(&text, "basic") {
        let (next, hits) = scan(text, &BASIC_RE, |_, caps| {
            match decode_base64_text(group(caps, 2)) {
                Some(decoded) if decoded.contains(':') => {
                    Step::Replace(splice(caps, 1, 2, PLACEHOLDER_BASIC_AUTH))
                }
                _ => Step::Resume(caps.get(2).map_or(0, |m| m.start())),
            }
        });
        text = next;
        record_hit(summary, CAT_BASIC_AUTH, hits);
    }
    if lower_has(&text, "cookie") {
        let (next, hits) = scan(text, &COOKIE_RE, |_, caps| match scrub_cookie_pairs(group(caps, 2)) {
            Some(pairs) => Step::Replace(format!("{}{pairs}", group(caps, 1))),
            None => Step::Skip,
        });
        text = next;
        record_hit(summary, CAT_SENSITIVE_FIELD, hits);
    }
    text
}

// ---------------------------------------------------------------------------------------------
// name = value
// ---------------------------------------------------------------------------------------------

static KEY_VALUE_RE: Lazy<Regex> = Lazy::new(|| {
    re(concat!(
        r#"(^|[^A-Za-z0-9_.-])(\\*["']?)([A-Za-z_][A-Za-z0-9_.-]{0,80})(\\*["']?\s*(?:=>|:=|=|:)\s*)"#,
        r#"(?:(\\*")([^"\\\r\n]*)(\\*")|(')([^'\\\r\n]*)(')|([^\s"'<>;,\\]+))"#,
    ))
});

static NAME_TRIGGER_RE: Lazy<Regex> = Lazy::new(|| {
    re(r"(?i)pass|pwd|secret|token|auth|key|cred|sess|sid|cookie|csrf|xsrf|mnemonic|seed|pin|otp|code|sig|jwt|bearer|pat|xprv")
});

static FLAG_RE: Lazy<Regex> = Lazy::new(|| {
    re(r#"((?:^|[\s"'`(\[])(--?[A-Za-z][A-Za-z0-9_-]{1,40})(?:=|\s+)\\*["']?)([^\s"'\\]+)"#)
});

static COMMAND_FLAG_RES: Lazy<Vec<Regex>> = Lazy::new(|| {
    let gap = r"(?:\s[^\r\n|;&]{0,200}?)?";
    vec![
        re(&format!(
            r#"((?:^|[^A-Za-z0-9_-])(?:(?:docker|podman|nerdctl|helm|oc|az|skopeo|buildah|crane|oras)\s[^\r\n|;&]{{0,80}}?login\b|sshpass|twine|mongo[a-z]*|rabbitmqadmin){gap}\s-p\s+\\*["']?)([^\s"'\\]+)"#
        )),
        re(&format!(
            r#"((?:^|[^A-Za-z0-9_-])(?:mysql[a-z]*|mariadb[a-z-]*){gap}\s-p)([^\s"'\\-][^\s"'\\]*)"#
        )),
        re(&format!(
            r#"((?:^|[^A-Za-z0-9_-])(?:redis-cli{gap}\s-a|(?:sqlcmd|bcp|osql|zip|unzip){gap}\s-P|ldap[a-z]+{gap}\s-w)\s+\\*["']?)([^\s"'\\]+)"#
        )),
        re(&format!(
            r#"((?:^|[^A-Za-z0-9_-])(?:curl|wget|http|https|ab|svn){gap}\s(?:-u|--user|--proxy-user)[ =]+\\*["']?[^\s:"'\\]+:)([^\s"'\\]+)"#
        )),
    ]
});

static COMMAND_WORD_RE: Lazy<Regex> = Lazy::new(|| {
    re(r"login|sshpass|twine|mongo|rabbitmqadmin|mysql|mariadb|redis-cli|sqlcmd|bcp|osql|zip|ldap|curl|wget|http|svn|(?:^|[^A-Za-z0-9_-])ab\s")
});

static PAIR_RE: Lazy<Regex> = Lazy::new(|| {
    re(r#"(["']([A-Za-z_][A-Za-z0-9_.-]{2,60})["']\s*,\s*["'])([^"'\\\r\n]+)(["'])"#)
});

static XML_RE: Lazy<Regex> =
    Lazy::new(|| re(r"(<([A-Za-z][A-Za-z0-9_.:-]{1,60})>)([^<>\r\n]{1,400})(</)"));

static HTML_VALUE_RE: Lazy<Regex> = Lazy::new(|| {
    re(r#"(?i)(<[A-Za-z][A-Za-z0-9_.:-]{0,60}\s[^<>]*?(?:value|content)\s*=\s*["'])([^"']+)(["'][^<>]*>)"#)
});

static HTML_NAME_RE: Lazy<Regex> =
    Lazy::new(|| re(r#"(?i)(?:name|property|id|key)\s*=\s*["']?([A-Za-z0-9_.:-]+)"#));

/// `<property name="connection.password">value</property>`: the name is an attribute.
static XML_NAMED_RE: Lazy<Regex> = Lazy::new(|| {
    re(concat!(
        r#"(?i)(<[A-Za-z][A-Za-z0-9_.:-]{0,60}\s[^<>]*?(?:name|key|id)\s*=\s*["']([A-Za-z0-9_.:-]+)["'][^<>]*>)"#,
        r"([^<>\r\n]{1,400})(</)",
    ))
});

/// `name: DB_PASSWORD` on one line and `value: ...` on the next, as container manifests write it.
static NAME_VALUE_LINES_RE: Lazy<Regex> = Lazy::new(|| {
    re(concat!(
        r#"((?:^|[^A-Za-z0-9_])name\\*["']?\s*:\s*\\*["']?([A-Za-z_][A-Za-z0-9_.-]{2,80})\\*["']?\s*(?:\\n|[\r\n,])\s*"#,
        r#"\\*["']?value\\*["']?\s*:\s*\\*["']?)([^\s"'\\,}]+)"#,
    ))
});

static HTML_PASSWORD_TYPE_RE: Lazy<Regex> =
    Lazy::new(|| re(r#"(?i)type\s*=\s*["']?password"#));

static PROSE_RE: Lazy<Regex> = Lazy::new(|| {
    re(concat!(
        r"(?i)((?:^|[^A-Za-z0-9_])(?:password|passwd|passphrase|passcode|pwd|pin|secret|token|api key|apikey)",
        r#"\s+(?:is|was|to|as)\s+\\*["'`]?)([^\s"'`\\,;]{6,})"#,
    ))
});

/// In `a=1&b=2` the `&` ends the value. In `PASS=Tr0ub&dor` it is part of the password.
static NEXT_PARAM_RE: Lazy<Regex> = Lazy::new(|| re(r"&[A-Za-z_][A-Za-z0-9_.\[\]-]*="));

/// `auth=("user", "password")`, `HTTPBasicAuth("user", "password")`, `.login("user", "password")`.
static CALL_PAIR_RE: Lazy<Regex> = Lazy::new(|| {
    re(concat!(
        r#"((?:auth\s*=\s*\(|[Bb]asic_?[Aa]uth\(|\.login\(|\.authenticate\()\s*["'][^"'\r\n]{0,80}["']\s*,\s*["'])"#,
        r#"([^"'\\\r\n]+)(["'])"#,
    ))
});

/// A secret word, a space, then one long random string: `aws_secret_access_key wJalr...`.
static SPACED_LABEL_RE: Lazy<Regex> = Lazy::new(|| {
    re(concat!(
        r"(?i)((?:^|[^A-Za-z0-9])(?:[A-Za-z0-9_-]{0,40}[_-])?",
        r"(?:password|passwd|passphrase|secret|token|api[ _-]?key|access[ _-]?key|secret[ _-]?key|private[ _-]?key|credential)s?",
        r#"\s+\\*["'`]?)([A-Za-z0-9+/_=.~%-]{20,})"#,
    ))
});

/// `INSERT INTO users (login, password) VALUES (`: the column list names each value that follows.
static SQL_INSERT_RE: Lazy<Regex> = Lazy::new(|| {
    re(r#"(?i)insert\s+into\s+[A-Za-z0-9_."`\[\]]+\s*\(([^()]{1,800})\)\s*values\s*\("#)
});

static DOTTED_IDENT_RE: Lazy<Regex> =
    Lazy::new(|| re(r"^[A-Za-z_][A-Za-z_]*(?:\.[A-Za-z_][A-Za-z_]*)+$"));

const TYPE_WORDS: &[&str] = &[
    "string", "str", "int", "integer", "bool", "boolean", "number", "object", "any", "text",
    "varchar", "char", "bytes", "secretstr",
];

const PASSWORD_WORDS: &[&str] = &["password", "passwd", "pwd", "passphrase"];

/// Returns `true` when an unquoted value under a secret-sounding name is code that refers to the
/// secret, not the secret itself (`password=password`, `token = self.token`, `secret: str`).
fn is_code_reference(key: &str, value: &str) -> bool {
    if value.contains('(') || value.contains('[') || value.contains('{') {
        return true;
    }
    let lower = value.to_ascii_lowercase();
    if lower == key.to_ascii_lowercase() || TYPE_WORDS.contains(&lower.as_str()) {
        return true;
    }
    if DOTTED_IDENT_RE.is_match(value) {
        return true;
    }
    let ident = value.bytes().all(|b| b.is_ascii_alphabetic() || b == b'_');
    ident && classify_name(value) != NameClass::None
}

fn ends_with_password_word(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    PASSWORD_WORDS.iter().any(|w| lower.ends_with(w))
}

fn strip_trailing_punctuation(value: &str) -> &str {
    value.trim_end_matches([')', ']', '}', '.', ':', '&'])
}

fn bare_value_is_secret(key: &str, class: NameClass, value: &str) -> bool {
    if class != NameClass::Strong {
        return value_is_secret_for(class, value);
    }
    value.chars().count() >= 3
        && !is_non_secret_value(value)
        && !is_code_reference(key, value)
        && !(is_path_like(value) && !ends_with_password_word(key))
}

fn placeholder_for(key: &str, value: &str) -> &'static str {
    let hex = value.strip_prefix("0x").unwrap_or(value);
    if hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()) && is_private_key_name(key) {
        PLACEHOLDER_EVM_PRIVKEY
    } else {
        PLACEHOLDER_SENSITIVE_FIELD
    }
}

fn decide_key_value(input: &str, caps: &Captures) -> Step {
    let key = group(caps, 3);
    // Look again from the last character of the separator, so that it can stand in front of the
    // next name: in `$env:API_TOKEN = "..."` the value of `env` is itself a name.
    let resume = Step::Resume(caps.get(4).map_or(0, |m| m.end().saturating_sub(1)));
    if !NAME_TRIGGER_RE.is_match(key) {
        return resume;
    }
    let class = classify_name(key);
    if class == NameClass::None {
        return resume;
    }
    let flat = key.to_ascii_lowercase().replace(['-', '_'], "");
    if flat == "cookie" || flat == "setcookie" || flat.ends_with("authorization") {
        return resume;
    }
    let head = format!("{}{}{}{}", group(caps, 1), group(caps, 2), key, group(caps, 4));
    for (open, content, close) in [(5, 6, 7), (8, 9, 10)] {
        if caps.get(open).is_some() {
            let value = group(caps, content);
            let secret = if class == NameClass::Strong {
                !is_non_secret_value(value)
            } else {
                value_is_secret_for(class, value)
            };
            if !secret {
                return resume;
            }
            return Step::Replace(format!(
                "{head}{}{}{}",
                group(caps, open),
                placeholder_for(key, value),
                group(caps, close)
            ));
        }
    }
    let mut raw = group(caps, 11);
    let mut cut_tail = "";
    if let Some(next_param) = NEXT_PARAM_RE.find(raw) {
        cut_tail = &raw[next_param.start()..];
        raw = &raw[..next_param.start()];
    }
    let value = strip_trailing_punctuation(raw);
    if !bare_value_is_secret(key, class, value) {
        return resume;
    }
    if class == NameClass::Strong
        && group(caps, 4).contains(':')
        && value.bytes().all(|b| b.is_ascii_alphabetic())
    {
        // `Password: Enter your password` is a sentence, not a setting.
        let after = &input.as_bytes()[caps.get(0).map_or(0, |m| m.end())..];
        if after.len() >= 2 && after[0] == b' ' && after[1].is_ascii_alphabetic() {
            return resume;
        }
    }
    if !cut_tail.is_empty() {
        // Hand the next parameter back so it is looked at as a pair of its own.
        return Step::ReplacePrefix(
            format!("{head}{}{}", placeholder_for(key, value), &raw[value.len()..]),
            cut_tail.len(),
        );
    }
    Step::Replace(format!("{head}{}{}", placeholder_for(key, value), &raw[value.len()..]))
}

fn decide_flag(caps: &Captures) -> Step {
    let flag = group(caps, 2);
    let whole_start = caps.get(0).map_or(0, |m| m.start());
    let resume = Step::Resume(caps.get(2).map_or(whole_start, |m| m.end()));
    let name = flag.trim_start_matches('-');
    if !NAME_TRIGGER_RE.is_match(name) {
        return resume;
    }
    let class = classify_name(name);
    let value = group(caps, 3);
    if class == NameClass::None || value.starts_with('-') || !bare_value_is_secret(name, class, value) {
        return resume;
    }
    Step::Replace(splice(caps, 1, 3, placeholder_for(name, value)))
}

/// Reads one SQL value starting at `at`: a quoted string (`''` and `\'` stay inside it) or a bare
/// word. Returns where the value's content starts and ends, and where the value ends.
fn sql_value(bytes: &[u8], at: usize) -> Option<(usize, usize, usize)> {
    let mut i = at;
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    let quote = *bytes.get(i)?;
    if quote == b'\'' || quote == b'"' {
        let start = i + 1;
        let mut j = start;
        while j < bytes.len() {
            if bytes[j] == b'\\' {
                j += 2;
                continue;
            }
            if bytes[j] == quote {
                if bytes.get(j + 1) == Some(&quote) {
                    j += 2;
                    continue;
                }
                return Some((start, j, j + 1));
            }
            if bytes[j] == b'\n' {
                return None;
            }
            j += 1;
        }
        return None;
    }
    let mut j = i;
    while j < bytes.len() && !matches!(bytes[j], b',' | b')') && !bytes[j].is_ascii_whitespace() {
        j += 1;
    }
    Some((i, j, j))
}

/// `INSERT INTO users (login, password) VALUES ('jsmith', '...')`: each value is judged by the
/// name of its column. Only the first row of values is read.
fn scrub_sql_inserts(text: String, hits: &mut u32) -> String {
    let mut out = String::new();
    let mut last = 0usize;
    for caps in SQL_INSERT_RE.captures_iter(&text) {
        let Some(whole) = caps.get(0) else { continue };
        if whole.start() < last {
            continue;
        }
        let columns: Vec<String> = group(&caps, 1)
            .split(',')
            .map(|c| c.trim().trim_matches(|ch| matches!(ch, '"' | '`' | '[' | ']')).to_string())
            .collect();
        let classes: Vec<NameClass> = columns.iter().map(|c| classify_name(c)).collect();
        if classes.iter().all(|c| *c == NameClass::None) {
            continue;
        }
        let bytes = text.as_bytes();
        let mut at = whole.end();
        for class in &classes {
            let Some((start, end, after)) = sql_value(bytes, at) else { break };
            let value = &text[start..end];
            let secret = match class {
                NameClass::None => false,
                NameClass::Strong => !value.is_empty() && !is_non_secret_value(value) && !value.eq_ignore_ascii_case("null"),
                other => value_is_secret_for(*other, value),
            };
            if secret {
                out.push_str(&text[last..start]);
                out.push_str(PLACEHOLDER_SENSITIVE_FIELD);
                last = end;
                *hits += 1;
            }
            at = after;
            while at < bytes.len() && bytes[at].is_ascii_whitespace() {
                at += 1;
            }
            if bytes.get(at) != Some(&b',') {
                break;
            }
            at += 1;
        }
    }
    if last == 0 {
        return text;
    }
    out.push_str(&text[last..]);
    out
}

pub fn scrub_named_values(mut text: String, summary: &mut RedactionSummary) -> String {
    let mut hits = 0u32;
    if (text.contains("INSERT") || text.contains("insert") || text.contains("Insert")) && text.contains('(') {
        text = scrub_sql_inserts(text, &mut hits);
    }
    let dashed = text.contains(" -") || text.starts_with('-');
    if dashed && COMMAND_WORD_RE.is_match(&text) {
        for pattern in COMMAND_FLAG_RES.iter() {
            let (next, n) = scan(text, pattern, |_, caps| {
                let value = group(caps, 2);
                if value.starts_with('-') || is_non_secret_value(value) {
                    return Step::Skip;
                }
                Step::Replace(splice(caps, 1, 2, PLACEHOLDER_SENSITIVE_FIELD))
            });
            text = next;
            hits += n;
        }
    }
    if !NAME_TRIGGER_RE.is_match(&text) {
        record_hit(summary, CAT_SENSITIVE_FIELD, hits);
        return text;
    }
    if text.contains('=') || text.contains(':') {
        let (next, n) = scan(text, &KEY_VALUE_RE, decide_key_value);
        text = next;
        hits += n;
    }
    if dashed {
        let (next, n) = scan(text, &FLAG_RE, |_, caps| decide_flag(caps));
        text = next;
        hits += n;
    }
    if text.contains(',') && (text.contains('"') || text.contains('\'')) {
        let (next, n) = scan(text, &PAIR_RE, |_, caps| {
            let name = group(caps, 2);
            let value = group(caps, 3);
            let class = classify_name(name);
            let secret = match class {
                NameClass::None => false,
                NameClass::Strong => !is_non_secret_value(value),
                other => value_is_secret_for(other, value),
            };
            if !secret {
                return Step::Resume(caps.get(2).map_or(0, |m| m.end()) + 1);
            }
            Step::Replace(splice(caps, 1, 3, PLACEHOLDER_SENSITIVE_FIELD))
        });
        text = next;
        hits += n;
    }
    if text.contains('(') && text.contains(',') {
        let (next, n) = scan(text, &CALL_PAIR_RE, |_, caps| {
            if is_non_secret_value(group(caps, 2)) {
                return Step::Skip;
            }
            Step::Replace(splice(caps, 1, 2, PLACEHOLDER_SENSITIVE_FIELD))
        });
        text = next;
        hits += n;
    }
    {
        let (next, n) = scan(text, &SPACED_LABEL_RE, |_, caps| {
            let value = strip_trailing_punctuation(group(caps, 2));
            if !crate::names::is_opaque(value) {
                return Step::Resume(caps.get(2).map_or(0, |m| m.start()));
            }
            Step::Replace(format!(
                "{}{PLACEHOLDER_SENSITIVE_FIELD}{}",
                group(caps, 1),
                &group(caps, 2)[value.len()..]
            ))
        });
        text = next;
        hits += n;
    }
    if text.contains("</") {
        let (next, n) = scan(text, &XML_RE, |_, caps| {
            let class = classify_name(group(caps, 2));
            let value = group(caps, 3).trim();
            let secret = match class {
                NameClass::None => false,
                NameClass::Strong => !is_non_secret_value(value),
                other => value_is_secret_for(other, value),
            };
            if !secret {
                return Step::Resume(caps.get(1).map_or(0, |m| m.end()));
            }
            Step::Replace(splice(caps, 1, 3, PLACEHOLDER_SENSITIVE_FIELD))
        });
        text = next;
        hits += n;
    }
    if text.contains("</") && text.contains('=') {
        let (next, n) = scan(text, &XML_NAMED_RE, |_, caps| {
            let class = classify_name(group(caps, 2));
            let value = group(caps, 3).trim();
            let secret = match class {
                NameClass::None => false,
                NameClass::Strong => !is_non_secret_value(value),
                other => value_is_secret_for(other, value),
            };
            if !secret {
                return Step::Resume(caps.get(1).map_or(0, |m| m.end()));
            }
            Step::Replace(splice(caps, 1, 3, PLACEHOLDER_SENSITIVE_FIELD))
        });
        text = next;
        hits += n;
    }
    if text.contains("value") && text.contains("name") {
        let (next, n) = scan(text, &NAME_VALUE_LINES_RE, |_, caps| {
            let class = classify_name(group(caps, 2));
            let value = group(caps, 3);
            let secret = match class {
                NameClass::None => false,
                NameClass::Strong => !is_non_secret_value(value),
                other => value_is_secret_for(other, value),
            };
            if !secret {
                return Step::Resume(caps.get(2).map_or(0, |m| m.end()));
            }
            Step::Replace(splice(caps, 1, 3, PLACEHOLDER_SENSITIVE_FIELD))
        });
        text = next;
        hits += n;
    }
    if text.contains('<') && (text.contains("alue") || text.contains("ontent") || text.contains("ALUE") || text.contains("ONTENT")) {
        let (next, n) = scan(text, &HTML_VALUE_RE, |_, caps| {
            let value = group(caps, 2);
            let tag = format!("{}{}", group(caps, 1), group(caps, 3));
            let mut secret = HTML_PASSWORD_TYPE_RE.is_match(&tag) && !is_non_secret_value(value);
            for name in HTML_NAME_RE.captures_iter(&tag) {
                secret = secret || value_is_secret_for(classify_name(group(&name, 1)), value);
            }
            if !secret {
                return Step::Skip;
            }
            Step::Replace(splice(caps, 1, 2, PLACEHOLDER_SENSITIVE_FIELD))
        });
        text = next;
        hits += n;
    }
    if text.contains(" is ") || text.contains(" was ") || text.contains(" to ") || text.contains(" as ") {
        let (next, n) = scan(text, &PROSE_RE, |_, caps| {
            let raw = group(caps, 2);
            let value = strip_trailing_punctuation(raw);
            if !looks_secret(value, 6) {
                return Step::Resume(caps.get(2).map_or(0, |m| m.start()));
            }
            Step::Replace(format!(
                "{}{PLACEHOLDER_SENSITIVE_FIELD}{}",
                group(caps, 1),
                &raw[value.len()..]
            ))
        });
        text = next;
        hits += n;
    }
    record_hit(summary, CAT_SENSITIVE_FIELD, hits);
    text
}

// ---------------------------------------------------------------------------------------------
// Wallet keys
// ---------------------------------------------------------------------------------------------

static LABELLED_HEX_RE: Lazy<Regex> = Lazy::new(|| {
    re(concat!(
        r"(?i)((?:^|[^A-Za-z0-9])(?:private[ _-]?key|priv[ _-]?key|privkey|secret[ _-]?key|signing[ _-]?key",
        r"|signer[ _-]?key|wallet[ _-]?key|deployer[ _-]?key|keypair(?:[ _-]?hex)?|seed(?:[ _-]?hex)?|secret|pk)",
        r#"\\*["']?\s*(?:[:=]|=>)?\s*\\*["']?(?:0x)?)([0-9a-f]{128}|[0-9a-f]{64})($|[^0-9a-z])"#,
    ))
});

static EVM_KEY_RE: Lazy<Regex> =
    Lazy::new(|| re(r"(^|[^A-Za-z0-9])(0[xX][0-9a-fA-F]{64})($|[^0-9A-Za-z])"));

static HASH_CONTEXT_RE: Lazy<Regex> = Lazy::new(|| {
    re(r"tx|transaction|hash|block|receipt|topic|root|digest|keccak|sha3|sha256|commit|checksum|proof|leaf|salt|bytes32")
});

static KEY_CONTEXT_RE: Lazy<Regex> =
    Lazy::new(|| re(r"key|secret|priv|signer|seed|mnemonic|pk[^a-z]|(?:^|[^a-z])(?:with|using|via)[^a-z0-9]*$"));

static HD_KEY_RE: Lazy<Regex> =
    Lazy::new(|| re(r"(^|[^A-Za-z0-9])([xyzYZtuvUV]prv[1-9A-HJ-NP-Za-km-z]{90,115})"));

static WIF_RE: Lazy<Regex> = Lazy::new(|| {
    re(r"(^|[^A-Za-z0-9+/_-])(5[HJK][1-9A-HJ-NP-Za-km-z]{49}|[KL][1-9A-HJ-NP-Za-km-z]{51})($|[^A-Za-z0-9+/=_-])")
});

fn same_line_before(input: &str, at: usize, width: usize) -> String {
    let mut from = at.saturating_sub(width);
    while !input.is_char_boundary(from) {
        from += 1;
    }
    let window = &input[from..at];
    let line = window.rsplit(['\n', '\r']).next().unwrap_or(window);
    line.to_ascii_lowercase()
}

fn same_line_after(input: &str, at: usize, width: usize) -> String {
    let mut to = (at + width).min(input.len());
    while !input.is_char_boundary(to) {
        to -= 1;
    }
    let window = &input[at..to];
    let line = window.split(['\n', '\r']).next().unwrap_or(window);
    line.to_ascii_lowercase()
}

/// Returns `true` when the words around a `0x` + 64 hex value say it is a public hash. A value
/// right after "with", "using" or "via" is what something was done with, so it is not one.
fn is_hash_context(input: &str, start: usize, end: usize) -> bool {
    let before = same_line_before(input, start, 48);
    if KEY_CONTEXT_RE.is_match(&before) {
        return false;
    }
    HASH_CONTEXT_RE.is_match(&before) || HASH_CONTEXT_RE.is_match(&same_line_after(input, end, 32))
}

pub fn scrub_wallet_keys(
    mut text: String,
    summary: &mut RedactionSummary,
    evm: bool,
    allow_public_hash: bool,
    wif: bool,
    longest_run: usize,
) -> String {
    if longest_run < 51 {
        return text;
    }
    if evm {
        let (next, hits) = scan(text, &LABELLED_HEX_RE, |_, caps| {
            Step::Replace(splice(caps, 1, 2, PLACEHOLDER_EVM_PRIVKEY))
        });
        text = next;
        record_hit(summary, CAT_EVM_PRIVKEY, hits);
        if !allow_public_hash && (text.contains("0x") || text.contains("0X")) {
            let (next, hits) = scan(text, &EVM_KEY_RE, |input, caps| {
                let m = caps.get(2).expect("group 2 always matches");
                if is_hash_context(input, m.start(), m.end()) {
                    return Step::Resume(m.end());
                }
                Step::Replace(splice(caps, 1, 2, PLACEHOLDER_EVM_PRIVKEY))
            });
            text = next;
            record_hit(summary, CAT_EVM_PRIVKEY, hits);
        }
    }
    if wif {
        if text.contains("prv") {
            let (next, hits) = scan(text, &HD_KEY_RE, |_, caps| {
                Step::Replace(splice(caps, 1, 2, PLACEHOLDER_HD_WALLET_KEY))
            });
            text = next;
            record_hit(summary, CAT_HD_WALLET_KEY, hits);
        }
        let (next, hits) =
            scan(text, &WIF_RE, |_, caps| Step::Replace(splice(caps, 1, 2, PLACEHOLDER_BTC_WIF_KEY)));
        text = next;
        record_hit(summary, CAT_BTC_WIF_KEY, hits);
    }
    text
}
