//! High-speed built-in secret & PII detectors, JSON path matcher, and helper utilities.

use once_cell::sync::Lazy;
use regex::{Captures, Regex};
use serde_json::Value;

use crate::config::{JsonPathRule, RedactError};

// Typed placeholders.
pub const PLACEHOLDER_PEM_PRIVKEY: &str = "[REDACTED:PEM_PRIVKEY]";
pub const PLACEHOLDER_EVM_PRIVKEY: &str = "[REDACTED:EVM_PRIVKEY]";
pub const PLACEHOLDER_SOLANA_PRIVKEY: &str = "[REDACTED:SOLANA_PRIVKEY]";
pub const PLACEHOLDER_BTC_WIF_KEY: &str = "[REDACTED:BTC_WIF_KEY]";
pub const PLACEHOLDER_JWT: &str = "[REDACTED:JWT]";
pub const PLACEHOLDER_BEARER_TOKEN: &str = "Bearer [REDACTED:BEARER_TOKEN]";
pub const PLACEHOLDER_API_KEY: &str = "[REDACTED:API_KEY]";
pub const PLACEHOLDER_RPC_KEY: &str = "[REDACTED:RPC_KEY]";
pub const PLACEHOLDER_URL_CREDENTIALS: &str = "[REDACTED:URL_CREDENTIALS]";
pub const PLACEHOLDER_EMAIL: &str = "[REDACTED:EMAIL]";
pub const PLACEHOLDER_SSN: &str = "[REDACTED:SSN]";
pub const PLACEHOLDER_CREDIT_CARD: &str = "[REDACTED:CREDIT_CARD]";
pub const PLACEHOLDER_SENSITIVE_FIELD: &str = "[REDACTED:SENSITIVE_FIELD]";

// Category labels recorded in `RedactionSummary::categories`.
pub const CAT_PEM_PRIVKEY: &str = "PEM_PRIVKEY";
pub const CAT_EVM_PRIVKEY: &str = "EVM_PRIVKEY";
pub const CAT_SOLANA_PRIVKEY: &str = "SOLANA_PRIVKEY";
pub const CAT_BTC_WIF_KEY: &str = "BTC_WIF_KEY";
pub const CAT_SEED_PHRASE: &str = "SEED_PHRASE";
pub const CAT_JWT: &str = "JWT";
pub const CAT_BEARER_TOKEN: &str = "BEARER_TOKEN";
pub const CAT_API_KEY: &str = "API_KEY";
pub const CAT_RPC_KEY: &str = "RPC_KEY";
pub const CAT_URL_CREDENTIALS: &str = "URL_CREDENTIALS";
pub const CAT_EMAIL: &str = "EMAIL";
pub const CAT_SSN: &str = "SSN";
pub const CAT_CREDIT_CARD: &str = "CREDIT_CARD";
pub const CAT_SENSITIVE_FIELD: &str = "SENSITIVE_FIELD";
pub const CAT_JSON_PATH: &str = "JSON_PATH";

// Compiled regex detectors (initialized once via `once_cell::sync::Lazy`).

pub static SOLANA_CONTEXT_BASE58_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r#"(?i)(\b(?:(?:solana[_\s-]*)?(?:private[_\s-]*key|priv[_\s-]*key|secret[_\s-]*key|signing[_\s-]*key|keypair|wallet[_\s-]*key|wallet[_\s-]*secret|payer[_\s-]*key|privkey|secret)(?:\s*["']?\s*[:=]\s*|\s+)|(?:solana[_\s-]*key|key)\s*["']?\s*[:=]\s*)["']?)([1-9A-HJ-NP-Za-km-z]{87,88})\b"#,
    )
    .expect("valid Solana contextual base58 regex")
});

pub static SOLANA_BASE58_TOKEN_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"\b[1-9A-HJ-NP-Za-km-z]{87,88}\b").expect("valid Solana base58 token regex")
});

/// Normalize a JSON key name by lowercasing ASCII letters and removing `_`, `-`, and whitespace.
pub fn normalize_field_name(key: &str) -> String {
    key.chars()
        .filter(|c| *c != '_' && *c != '-' && !c.is_whitespace())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

const PUBLIC_HASH_NAMES: &[&str] = &[
    "hash", "hashes", "txhash", "txhashes", "txid", "txids", "tx", "txs", "transaction",
    "transactions", "transactionhash", "transactionhashes", "blockhash", "prevhash", "parenthash",
    "merkleroot", "stateroot", "receiptsroot", "transactionsroot", "roothash", "blobhash",
    "eventhash", "keyhash", "topics", "topic", "proof", "digest", "root", "commitment",
    "codehash", "storagehash", "logsbloom", "mixhash", "sha3uncles", "uncles", "blobversionedhashes",
];

/// Returns `true` if `key` names a public blockchain or audit hash, so a direct `0x` + 64-hex
/// value under it (or in an array under it) is kept and not treated as an EVM private key.
///
/// A private key stored under one of these names is therefore kept too. That is the price of
/// keeping transaction hashes readable.
pub fn is_public_hash_key(key: &str) -> bool {
    let check = |raw: &str| {
        let norm = normalize_field_name(raw);
        PUBLIC_HASH_NAMES.contains(&norm.as_str())
            || norm.ends_with("txhash")
            || norm.ends_with("blockhash")
            || norm.ends_with("transactionhash")
    };
    check(key) || key.rsplit_once('.').is_some_and(|(_, last)| check(last))
}

/// Adds `count` scrubbed values of `category` to a summary.
pub fn record_hit(summary: &mut fm_core::RedactionSummary, category: &str, count: u32) {
    if count == 0 {
        return;
    }
    summary.secrets_scrubbed = summary.secrets_scrubbed.saturating_add(count);
    if !summary.categories.iter().any(|c| c == category) {
        summary.categories.push(category.to_string());
    }
}

/// Returns `true` when a JSON key names a secret even if it is compound (`db_password`,
/// `userPassword`, `session_token`). A key that also names a policy or count (`password_policy`)
/// stays visible.
pub fn is_builtin_sensitive_field_name(key: &str) -> bool {
    matches!(
        crate::names::classify_name(key),
        crate::names::NameClass::Strong | crate::names::NameClass::Weak(_)
    )
}

/// Returns `true` if `s` is strictly 64 bare hex digits (no `0x` prefix), used when a value
/// appears under a sensitive JSON field name like `private_key`.
pub fn is_exact_bare_hex64(s: &str) -> bool {
    s.len() == 64 && s.as_bytes().iter().all(|b| b.is_ascii_hexdigit())
}

/// Returns `true` if `s` is strictly `0x` (or `0X`) followed by exactly 64 hex digits.
pub fn is_exact_evm_hex64(s: &str) -> bool {
    s.len() == 66
        && (s.starts_with("0x") || s.starts_with("0X"))
        && s.as_bytes()[2..].iter().all(|b| b.is_ascii_hexdigit())
}

/// Returns `true` if `arr` is a 64-element JSON array of integers all in `0..=255`
/// (standard Solana keypair JSON representation).
pub fn is_solana_keypair_array(arr: &[Value]) -> bool {
    arr.len() == 64 && arr.iter().all(|v| v.as_u64().is_some_and(|n| n <= 255))
}

/// Returns `true` if `key` indicates a key/secret JSON field where an 87–88 char base58
/// token should be redacted as a Solana private key (while preserving public keys and tx signatures).
pub fn is_solana_key_field(key: &str) -> bool {
    let check = |raw: &str| -> bool {
        let norm = normalize_field_name(raw);
        if norm.is_empty() {
            return false;
        }
        // Explicitly never treat public keys or transaction signatures as private keys.
        if norm == "publickey"
            || norm == "pubkey"
            || norm == "signature"
            || norm == "txsignature"
            || norm == "txsig"
            || norm == "address"
            || norm == "txhash"
            || norm == "hash"
            || norm.ends_with("publickey")
            || norm.ends_with("pubkey")
            || norm.ends_with("signature")
        {
            return false;
        }

        matches!(
            norm.as_str(),
            "key"
                | "secret"
                | "keypair"
                | "seed"
                | "seedphrase"
                | "mnemonic"
                | "credential"
                | "credentials"
                | "private"
        ) || norm.contains("privkey")
            || norm.contains("privatekey")
            || norm.contains("secretkey")
            || norm.contains("signingkey")
            || norm.contains("walletkey")
            || norm.contains("payerkey")
            || norm.contains("keypair")
            || norm.contains("solanakey")
            || norm.contains("secret")
    };

    if check(key) {
        return true;
    }
    if let Some((_, last)) = key.rsplit_once('.') {
        return check(last);
    }
    false
}

/// Scans a string for JSON-serialized 64-byte Solana integer arrays `[b0, b1, ..., b63]`
/// where every element is an integer in `0..=255`, replacing them with `[REDACTED:SOLANA_PRIVKEY]`.
pub fn redact_solana_byte_array_in_str(input: &str) -> (String, u32) {
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut spans: Vec<(usize, usize)> = Vec::new();

    while i < len {
        if bytes[i] == b'[' {
            if let Some(end) = match_64_byte_array_at(bytes, i) {
                spans.push((i, end));
                i = end;
                continue;
            }
        }
        i += 1;
    }

    if spans.is_empty() {
        return (input.to_string(), 0);
    }

    let mut out = String::with_capacity(input.len());
    let mut cursor = 0usize;
    for &(start, end) in &spans {
        out.push_str(&input[cursor..start]);
        out.push_str(PLACEHOLDER_SOLANA_PRIVKEY);
        cursor = end;
    }
    out.push_str(&input[cursor..]);

    (out, spans.len() as u32)
}

/// Attempts to parse `[b0, b1, ..., b63]` starting at `bytes[start] == b'['`.
/// Returns `Some(end_exclusive)` on an exact 64-element byte array match.
fn match_64_byte_array_at(bytes: &[u8], start: usize) -> Option<usize> {
    let len = bytes.len();
    let mut pos = start + 1;
    let mut count = 0usize;

    loop {
        while pos < len && bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        if pos >= len || !bytes[pos].is_ascii_digit() {
            return None;
        }

        let digit_start = pos;
        let mut val: u16 = 0;
        while pos < len && bytes[pos].is_ascii_digit() {
            if pos - digit_start >= 3 {
                return None;
            }
            val = val * 10 + (bytes[pos] - b'0') as u16;
            pos += 1;
        }
        if val > 255 {
            return None;
        }
        count += 1;

        while pos < len && bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        if pos >= len {
            return None;
        }

        if bytes[pos] == b',' {
            if count >= 64 {
                return None;
            }
            pos += 1;
        } else if bytes[pos] == b']' {
            return if count == 64 { Some(pos + 1) } else { None };
        } else {
            return None;
        }
    }
}

/// Returns `true` if `s` is already a standalone `[REDACTED:...]` placeholder
/// (not a mixed string containing additional unredacted content).
pub fn is_fully_redacted_placeholder(s: &str) -> bool {
    let trimmed = s.trim();
    if !trimmed.starts_with("[REDACTED:") || !trimmed.ends_with(']') {
        return false;
    }
    let inner = &trimmed[1..trimmed.len() - 1];
    !inner.contains('[') && !inner.contains(']') && !inner.chars().any(char::is_whitespace)
}

/// Standard Luhn checksum validation for payment card numbers (13–19 digits).
pub fn is_valid_luhn(digits: &[u8]) -> bool {
    if digits.len() < 13 || digits.len() > 19 {
        return false;
    }
    let mut sum: u32 = 0;
    let mut double = false;
    for &d in digits.iter().rev() {
        if d > 9 {
            return false;
        }
        let mut val = d as u32;
        if double {
            val *= 2;
            if val > 9 {
                val -= 9;
            }
        }
        sum += val;
        double = !double;
    }
    sum.is_multiple_of(10)
}

/// Replaces all matches of `re` with `placeholder`, skipping any match that already
/// contains `[REDACTED:` or equals `placeholder` (ensuring idempotent `rescrub`).
pub fn replace_all_counted(input: &str, re: &Regex, placeholder: &str) -> (String, u32) {
    if !re.is_match(input) {
        return (input.to_string(), 0);
    }

    let mut count = 0u32;
    let out = re.replace_all(input, |caps: &Captures<'_>| {
        let matched = caps.get(0).map(|m| m.as_str()).unwrap_or_default();
        if matched == placeholder || matched.contains("[REDACTED:") {
            return matched.to_string();
        }
        count = count.saturating_add(1);
        placeholder.to_string()
    });

    (out.into_owned(), count)
}

/// Compiled JSON path rule supporting dot-separated segments, `*` wildcards, and `**`.
#[derive(Debug, Clone)]
pub struct CompiledJsonPathRule {
    segments: Vec<PathSegment>,
    pub placeholder: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum PathSegment {
    Literal(String),
    SingleWildcard,
    MultiWildcard,
}

impl CompiledJsonPathRule {
    pub fn compile(rule: &JsonPathRule) -> Result<Self, RedactError> {
        let trimmed = rule.path.trim();
        let stripped = trimmed
            .strip_prefix("$.")
            .or_else(|| trimmed.strip_prefix('$'))
            .unwrap_or(trimmed);

        if stripped.is_empty() {
            return Err(RedactError::InvalidJsonPath {
                path: rule.path.clone(),
                reason: "path must not be empty".to_string(),
            });
        }

        // Normalize array wildcard notation `items[*].secret` -> `items.*.secret`.
        let normalized = stripped.replace("[*]", ".*");
        let normalized = normalized.strip_prefix('.').unwrap_or(&normalized);

        let mut segments = Vec::new();
        for raw_seg in normalized.split('.') {
            if raw_seg.is_empty() {
                return Err(RedactError::InvalidJsonPath {
                    path: rule.path.clone(),
                    reason: "path contains an empty segment".to_string(),
                });
            }
            match raw_seg {
                "**" => segments.push(PathSegment::MultiWildcard),
                "*" => segments.push(PathSegment::SingleWildcard),
                lit => segments.push(PathSegment::Literal(lit.to_ascii_lowercase())),
            }
        }

        Ok(Self {
            segments,
            placeholder: rule.placeholder.clone(),
        })
    }

    /// Returns `true` if `path` matches this rule.
    ///
    /// - Literal segments match case-insensitively.
    /// - A leading `*` (index 0, e.g., `*.private_key`) matches 1 or more prefix segments.
    /// - Any non-leading `*` (e.g., `users.*.token`, `headers.*`) matches exactly 1 segment.
    /// - `**` matches 0 or more segments.
    pub fn matches(&self, path: &[&str]) -> bool {
        self.matches_from(0, path, 0)
    }

    fn matches_from(&self, pat_idx: usize, path: &[&str], path_idx: usize) -> bool {
        if pat_idx == self.segments.len() {
            return path_idx == path.len();
        }

        match &self.segments[pat_idx] {
            PathSegment::MultiWildcard => {
                // `**` matches 0 or more segments.
                for next_path_idx in path_idx..=path.len() {
                    if self.matches_from(pat_idx + 1, path, next_path_idx) {
                        return true;
                    }
                }
                false
            }
            PathSegment::SingleWildcard => {
                if path_idx >= path.len() {
                    return false;
                }
                if pat_idx == 0 {
                    // Leading `*` (e.g., `*.private_key`) matches 1 or more prefix segments.
                    for next_path_idx in (path_idx + 1)..=path.len() {
                        if self.matches_from(pat_idx + 1, path, next_path_idx) {
                            return true;
                        }
                    }
                    false
                } else {
                    self.matches_from(pat_idx + 1, path, path_idx + 1)
                }
            }
            PathSegment::Literal(lit) => {
                if path_idx >= path.len() {
                    return false;
                }
                path[path_idx].eq_ignore_ascii_case(lit)
                    && self.matches_from(pat_idx + 1, path, path_idx + 1)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_path_wildcard_matching() {
        let exact = CompiledJsonPathRule::compile(&JsonPathRule {
            path: "wallet.seed".into(),
            placeholder: "[REDACTED:SEED]".into(),
        })
        .unwrap();
        assert!(exact.matches(&["wallet", "seed"]));
        assert!(exact.matches(&["Wallet", "Seed"]));
        assert!(!exact.matches(&["other", "wallet", "seed"]));
        assert!(!exact.matches(&["wallet", "address"]));

        let leading_star = CompiledJsonPathRule::compile(&JsonPathRule {
            path: "*.private_key".into(),
            placeholder: "[REDACTED:KEY]".into(),
        })
        .unwrap();
        assert!(leading_star.matches(&["wallet", "private_key"]));
        assert!(leading_star.matches(&["a", "b", "private_key"]));
        assert!(leading_star.matches(&["accounts", "0", "private_key"]));
        assert!(!leading_star.matches(&["wallet", "public_key"]));

        let middle_star = CompiledJsonPathRule::compile(&JsonPathRule {
            path: "users.*.token".into(),
            placeholder: "[REDACTED:TOKEN]".into(),
        })
        .unwrap();
        assert!(middle_star.matches(&["users", "0", "token"]));
        assert!(middle_star.matches(&["users", "alice", "token"]));
        assert!(!middle_star.matches(&["users", "token"]));
        assert!(!middle_star.matches(&["users", "a", "b", "token"]));
    }
}
