//! Field-name classification and value heuristics shared by the JSON and free-text rules.
//!
//! A name is `Strong` when it ends in a word that names a secret (`db_password`, `client_secret`,
//! `X-Api-Key`). It is `Weak` when it ends in a word that often, but not always, names one
//! (`token`, `auth`, `pin`). It is `Qualified` when a secret word is followed by something else
//! (`password_policy`, `secret_name`, `private_key_id`). Strong names are scrubbed unless the value
//! is plainly not a secret, weak names only when the value looks like one, and qualified names only
//! when the value is one long random string.

/// How strongly a field name suggests that its value is a secret.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NameClass {
    None,
    Strong,
    Weak(WeakKind),
    Qualified,
}

/// What a weak name needs from its value before the value is scrubbed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WeakKind {
    /// A value of 8 or more characters that mixes letters and digits.
    Token,
    /// A value of 20 or more characters that mixes letters and digits.
    Long,
    /// 4 to 12 digits, or a value that passes the `Token` test.
    Digits,
    /// A session id: 16 or more random characters that are not written as a UUID. Agent tools
    /// name a conversation with a UUID under `session_id`, and that is an id, not a login.
    Session,
}

const STRONG_WORDS: &[&str] = &[
    "accesstoken",
    "accountkey",
    "apikey",
    "apisecret",
    "apitoken",
    "authkey",
    "authorization",
    "authtoken",
    "bearertoken",
    "bottoken",
    "clientsecret",
    "cookie",
    "credential",
    "credentials",
    "csrf",
    "csrftoken",
    "encryptionkey",
    "idtoken",
    "masterkey",
    "mnemonic",
    "passphrase",
    "passwd",
    "password",
    "privatekey",
    "privkey",
    "pwd",
    "refreshtoken",
    "secret",
    "secretaccesskey",
    "secretkey",
    "seedphrase",
    "sessionkey",
    "sessiontoken",
    "setcookie",
    "sharedaccesskey",
    "signingkey",
    "walletsecret",
    "xprv",
    "xsrf",
    "xsrftoken",
];

const STRONG_SUFFIXES: &[&str] = &["password", "passwd", "passphrase", "secret"];

const WEAK_TOKEN_WORDS: &[&str] = &[
    "accesskey", "auth", "bearer", "cred", "creds", "jwt", "pass", "pat", "session", "sid", "token",
];
const WEAK_LONG_WORDS: &[&str] = &["code", "key"];
const WEAK_SESSION_WORDS: &[&str] = &["jsessionid", "phpsessid", "sessid", "sessionid"];
const WEAK_DIGIT_WORDS: &[&str] = &["otp", "pin"];

/// Trailing words that say how a value is written, not what it is (`private_key_pem`).
const TRANSPARENT_WORDS: &[&str] = &[
    "b64", "base64", "confirm", "confirmation", "current", "data", "hex", "new", "old", "pem",
    "plain", "plaintext", "raw", "str", "string", "text", "val", "value",
];

const TOKEN_CURSOR_WORDS: &[&str] = &["page", "next", "cursor", "continuation", "resume", "pagination"];

/// Field names whose direct value is personal data rather than a credential.
const PII_FIELD_WORDS: &[&str] = &[
    "ssn",
    "socialsecuritynumber",
    "socialsecurity",
    "cardnumber",
    "creditcard",
    "creditcardnumber",
    "ccnumber",
    "cvv",
    "cvc",
];

/// Splits a field name into lowercase words on `_`, `-`, `.`, whitespace and camelCase steps.
pub fn name_segments(key: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut cur = String::new();
    let mut prev_lower = false;
    for c in key.chars() {
        if c == '_' || c == '-' || c == '.' || c.is_whitespace() {
            push_segment(&mut parts, &mut cur);
            prev_lower = false;
            continue;
        }
        if c.is_ascii_uppercase() && prev_lower {
            push_segment(&mut parts, &mut cur);
        }
        prev_lower = c.is_ascii_lowercase();
        if c.is_ascii_alphanumeric() {
            cur.push(c.to_ascii_lowercase());
        }
    }
    push_segment(&mut parts, &mut cur);
    parts
}

fn push_segment(parts: &mut Vec<String>, cur: &mut String) {
    if !cur.is_empty() {
        parts.push(std::mem::take(cur));
    }
}

fn strong_at(segs: &[String], end: usize) -> bool {
    let last = segs[end].as_str();
    if STRONG_WORDS.contains(&last) {
        return true;
    }
    if STRONG_SUFFIXES
        .iter()
        .any(|s| last.len() > s.len() && last.ends_with(s))
    {
        return true;
    }
    for width in 2..=3usize {
        if end + 1 >= width {
            let joined: String = segs[end + 1 - width..=end].concat();
            if STRONG_WORDS.contains(&joined.as_str()) {
                return true;
            }
        }
    }
    false
}

fn weak_at(segs: &[String], end: usize) -> Option<WeakKind> {
    let last = segs[end].as_str();
    if last == "token" && end > 0 && TOKEN_CURSOR_WORDS.contains(&segs[end - 1].as_str()) {
        return None;
    }
    if WEAK_SESSION_WORDS.contains(&last) {
        return Some(WeakKind::Session);
    }
    if WEAK_TOKEN_WORDS.contains(&last) {
        return Some(WeakKind::Token);
    }
    if end > 0 {
        let joined = format!("{}{}", segs[end - 1], last);
        if WEAK_SESSION_WORDS.contains(&joined.as_str()) {
            return Some(WeakKind::Session);
        }
        if WEAK_TOKEN_WORDS.contains(&joined.as_str()) {
            return Some(WeakKind::Token);
        }
    }
    if WEAK_LONG_WORDS.contains(&last) {
        return Some(WeakKind::Long);
    }
    if WEAK_DIGIT_WORDS.contains(&last) {
        return Some(WeakKind::Digits);
    }
    None
}

/// Classifies a field name, a flag name, a header name or a `KEY=` name.
pub fn classify_name(key: &str) -> NameClass {
    let mut segs = name_segments(key);
    while segs.len() > 1 {
        let last = segs[segs.len() - 1].as_str();
        if TRANSPARENT_WORDS.contains(&last) || last.bytes().all(|b| b.is_ascii_digit()) {
            segs.pop();
        } else {
            break;
        }
    }
    if segs.is_empty() {
        return NameClass::None;
    }
    let end = segs.len() - 1;
    if strong_at(&segs, end) {
        return NameClass::Strong;
    }
    if let Some(kind) = weak_at(&segs, end) {
        return NameClass::Weak(kind);
    }
    for idx in 0..end {
        if strong_at(&segs, idx) || weak_at(&segs, idx).is_some() {
            return NameClass::Qualified;
        }
    }
    NameClass::None
}

/// Returns `true` when the name says the value is a signing or private key.
pub fn is_private_key_name(key: &str) -> bool {
    let joined: String = name_segments(key).concat();
    ["privatekey", "privkey", "secretkey", "signingkey", "signerkey", "walletkey", "deployerkey"]
        .iter()
        .any(|w| joined.contains(w))
        || joined == "pk"
        || joined.ends_with("pk") && joined.len() <= 12 && joined.len() > 2 && is_pk_prefix(&joined)
}

fn is_pk_prefix(joined: &str) -> bool {
    let head = &joined[..joined.len() - 2];
    ["signer", "deployer", "wallet", "owner", "admin", "eth", "evm", "sol"].contains(&head)
}

/// Returns `true` for field names that hold a card number, a card code or a US SSN.
pub fn is_pii_field_name(key: &str) -> bool {
    let segs = name_segments(key);
    let joined: String = segs.concat();
    PII_FIELD_WORDS.contains(&joined.as_str())
        || segs.last().is_some_and(|last| PII_FIELD_WORDS.contains(&last.as_str()))
        || (segs.len() >= 2 && {
            let tail = format!("{}{}", segs[segs.len() - 2], segs[segs.len() - 1]);
            PII_FIELD_WORDS.contains(&tail.as_str())
        })
}

const STOP_VALUES: &[&str] = &[
    "null", "none", "nil", "undefined", "true", "false", "yes", "no", "on", "off", "required",
    "optional", "redacted", "hidden", "masked", "removed", "omitted", "empty", "unset", "n/a", "na",
    "tbd", "missing", "invalid", "expired", "incorrect", "wrong", "disabled", "enabled", "set",
    "prompt", "ask", "stdin", "bearer", "basic", "digest", "negotiate", "token",
];

const CODE_REFERENCE_PREFIXES: &[&str] = &[
    "process.env",
    "os.environ",
    "os.getenv",
    "system.getenv",
    "getenv(",
    "env.",
    "env[",
    "env(",
    "secrets.",
    "vars.",
    "config.",
    "settings.",
    "self.",
    "this.",
    "args.",
    "opts.",
    "options.",
    "params.",
    "props.",
    "ctx.",
    "context.",
    "req.",
    "request.",
    "event.",
    "input.",
];

/// Start and end marks of a protected block of encoded binary data (see `encoded`).
pub const BLOB_OPEN: char = '\u{E000}';
pub const BLOB_CLOSE: char = '\u{E001}';

/// Returns `true` when a value can not be a secret: empty, already scrubbed, masked, a
/// placeholder, a variable reference or an ordinary status word.
pub fn is_non_secret_value(value: &str) -> bool {
    let v = value.trim();
    if v.is_empty() || v.contains("[REDACTED:") {
        return true;
    }
    if v.starts_with('$') || v.starts_with("{{") || v.starts_with("%(") {
        return true;
    }
    let bytes = v.as_bytes();
    let first = bytes[0];
    let last = bytes[bytes.len() - 1];
    if (first == b'<' && last == b'>')
        || (first == b'{' && last == b'}')
        || (first == b'%' && last == b'%' && v.len() > 2)
    {
        return true;
    }
    if v.chars().all(|c| matches!(c, '*' | 'x' | 'X' | '•' | '.' | '·' | '-' | '_' | '#' | '?' | '…')) {
        return true;
    }
    let lower = v.to_ascii_lowercase();
    if STOP_VALUES.contains(&lower.as_str()) {
        return true;
    }
    CODE_REFERENCE_PREFIXES.iter().any(|p| lower.starts_with(p))
}

/// Returns `true` for the 8-4-4-4-12 hex form of a UUID.
pub fn is_uuid(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() == 36
        && bytes.iter().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => *b == b'-',
            _ => b.is_ascii_hexdigit(),
        })
}

/// Returns `true` when a value is written like a file path or a URL. A base64 secret can start
/// with `/` too, so a value with a long random stretch between its slashes is not a path.
pub fn is_path_like(value: &str) -> bool {
    let v = value.trim();
    let prefixed = v.starts_with('/')
        || v.starts_with("~/")
        || v.starts_with("./")
        || v.starts_with("../")
        || v.contains("://")
        || (v.len() >= 3
            && v.as_bytes()[0].is_ascii_alphabetic()
            && v.as_bytes()[1] == b':'
            && matches!(v.as_bytes()[2], b'\\' | b'/'));
    prefixed && !v.split('/').any(is_random_part)
}

fn is_random_part(part: &str) -> bool {
    let has_digit = part.bytes().any(|b| b.is_ascii_digit());
    let has_alpha = part.bytes().any(|b| b.is_ascii_alphabetic());
    part.len() >= 16 && !part.contains('.') && ((has_digit && has_alpha) || mixed_case(part))
}

/// Returns `true` when a value has the shape of a generated secret: no spaces, at least
/// `min_len` characters, and letters mixed with digits (or a long mix of upper and lower case).
pub fn looks_secret(value: &str, min_len: usize) -> bool {
    let v = value.trim();
    if v.contains(BLOB_OPEN) {
        return true;
    }
    if v.chars().count() < min_len || v.chars().any(char::is_whitespace) {
        return false;
    }
    if is_non_secret_value(v) || is_path_like(v) {
        return false;
    }
    if is_wordy(v) {
        return false;
    }
    let has_digit = v.bytes().any(|b| b.is_ascii_digit());
    let has_alpha = v.bytes().any(|b| b.is_ascii_alphabetic());
    if has_digit && has_alpha {
        return true;
    }
    mixed_case(v) && v.len() >= 20 && distinct_chars(v) >= 12
}

fn mixed_case(v: &str) -> bool {
    v.bytes().any(|b| b.is_ascii_uppercase()) && v.bytes().any(|b| b.is_ascii_lowercase())
}

/// Returns `true` when a value is built from plain words joined by `_`, `-`, `.`, `/` or `:`
/// (`reports/2024/q3-final.csv`, `E_CONNECTION_REFUSED_BY_PEER_2`) and no part of it is a long
/// random string. Such values are names, paths and codes, not generated secrets.
pub fn is_wordy(value: &str) -> bool {
    let mut words = 0usize;
    for part in value.split(['_', '-', '.', '/', ':', '|']) {
        let has_digit = part.bytes().any(|b| b.is_ascii_digit());
        let has_alpha = part.bytes().any(|b| b.is_ascii_alphabetic());
        if part.len() >= 16 && ((has_digit && has_alpha) || mixed_case(part)) {
            return false;
        }
        if part.len() >= 3 && part.bytes().all(|b| b.is_ascii_alphabetic()) {
            let tail_lower = part[1..].bytes().all(|b| b.is_ascii_lowercase());
            let all_upper = part.bytes().all(|b| b.is_ascii_uppercase());
            if tail_lower || all_upper {
                words += 1;
            }
        }
    }
    words >= 2
}

/// Returns `true` when a value is one long random-looking string with no separators that a
/// path, a URL, an ARN or a sentence would have.
pub fn is_opaque(value: &str) -> bool {
    let v = value.trim();
    if v.contains(BLOB_OPEN) {
        return true;
    }
    looks_secret(v, 20)
        && v.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'_' | b'=' | b'.' | b'~' | b'%' | b'-')
        })
}

fn distinct_chars(v: &str) -> usize {
    let mut seen = [false; 256];
    let mut count = 0;
    for b in v.bytes() {
        if !seen[b as usize] {
            seen[b as usize] = true;
            count += 1;
        }
    }
    count
}

/// Decides whether a value under a classified name is scrubbed.
pub fn value_is_secret_for(class: NameClass, value: &str) -> bool {
    let v = value.trim();
    match class {
        NameClass::None => false,
        NameClass::Strong => !is_non_secret_value(v) && v.chars().count() >= 3,
        NameClass::Weak(WeakKind::Token) => looks_secret(v, 8),
        NameClass::Weak(WeakKind::Long) => looks_secret(v, 20),
        NameClass::Weak(WeakKind::Session) => !is_uuid(v) && looks_secret(v, 16),
        NameClass::Weak(WeakKind::Digits) => {
            (v.len() >= 4 && v.len() <= 12 && v.bytes().all(|b| b.is_ascii_digit())) || looks_secret(v, 8)
        }
        NameClass::Qualified => is_opaque(v),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_names_by_their_last_word() {
        for name in [
            "password", "db_password", "userPassword", "PGPASSWORD", "client_secret", "X-Api-Key",
            "aws_secret_access_key", "AWS_SECRET_KEY", "accessKeySecret", "private_key_base64",
            "sessionToken", "x-auth-token", "X-CSRF-Token", "AccountKey", "SharedAccessKey", "pwd",
            "passphrase", "Authorization", "refresh_token", "spring.datasource.password",
        ] {
            assert_eq!(classify_name(name), NameClass::Strong, "{name}");
        }
        for name in ["token", "auth", "pass", "PRIVATE-TOKEN", "X-Figma-Token", "connect.sid", "access_key"] {
            assert_eq!(classify_name(name), NameClass::Weak(WeakKind::Token), "{name}");
        }
        for name in ["session_id", "session.id", "claude.session_id", "JSESSIONID", "PHPSESSID"] {
            assert_eq!(classify_name(name), NameClass::Weak(WeakKind::Session), "{name}");
        }
        let session = NameClass::Weak(WeakKind::Session);
        assert!(!value_is_secret_for(session, "7b1c2c4e-52a1-4d0b-9c67-0a8f0e4f1a11"));
        assert!(!value_is_secret_for(session, "grok-sess-1"));
        assert!(value_is_secret_for(session, "s3Kq9vXw2LmZp8Rt4NcYb7Hd"));
        for name in ["key", "code", "stripeKey"] {
            assert_eq!(classify_name(name), NameClass::Weak(WeakKind::Long), "{name}");
        }
        assert_eq!(classify_name("pin"), NameClass::Weak(WeakKind::Digits));
        for name in [
            "password_policy", "secret_name", "private_key_id", "token_type", "secret_santa_budget",
            "token_endpoint", "password_required", "api_key_header", "token_count", "key_id",
        ] {
            assert_eq!(classify_name(name), NameClass::Qualified, "{name}");
        }
        for name in ["next_page_token", "page_token", "signature", "X-Amz-Signature", "author", "keywords", "total_tokens", "secrets_scrubbed", "monkey", "passed"] {
            assert_eq!(classify_name(name), NameClass::None, "{name}");
        }
    }

    #[test]
    fn value_checks_separate_secrets_from_settings() {
        assert!(value_is_secret_for(NameClass::Strong, "hunter2"));
        assert!(!value_is_secret_for(NameClass::Strong, "${DB_PASSWORD}"));
        assert!(!value_is_secret_for(NameClass::Strong, "********"));
        assert!(!value_is_secret_for(NameClass::Strong, "required"));
        assert!(!value_is_secret_for(NameClass::Strong, "process.env.DB_PASSWORD"));
        assert!(value_is_secret_for(NameClass::Weak(WeakKind::Token), "a8Kq02mZx9"));
        assert!(!value_is_secret_for(NameClass::Weak(WeakKind::Token), "oauth2"));
        assert!(!value_is_secret_for(NameClass::Weak(WeakKind::Token), "Hello"));
        assert!(value_is_secret_for(NameClass::Weak(WeakKind::Digits), "48210097"));
        assert!(!value_is_secret_for(NameClass::Weak(WeakKind::Long), "created_at_1"));
        assert!(value_is_secret_for(NameClass::Qualified, "3f9a1c0b7e2d4a6f8b1c3d5e7f9a0b2c4d6e8f1a"));
        assert!(!value_is_secret_for(NameClass::Qualified, "prod/db/main"));
        assert!(!value_is_secret_for(NameClass::Weak(WeakKind::Long), "reports/2024/q3-final.csv"));
        assert!(!value_is_secret_for(NameClass::Weak(WeakKind::Long), "E_CONNECTION_REFUSED_BY_PEER_2"));
        assert!(value_is_secret_for(NameClass::Weak(WeakKind::Token), "acme_live_key_9f8a7b6c5d4e3f2a1b0c"));
        assert!(!value_is_secret_for(NameClass::Qualified, "https://auth.example.com/oauth/token"));
        assert!(!value_is_secret_for(NameClass::Qualified, "/etc/ssl/private/server-2.key"));
    }
}
