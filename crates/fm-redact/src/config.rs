//! Configuration types and error definitions for `fm-redact`.

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// User-defined regex redaction rule applied to all string values.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomRedactionRule {
    pub name: String,
    pub pattern: String,
    pub placeholder: String,
}

/// User-defined JSON path redaction rule supporting dot-separated paths and `*` wildcards
/// (e.g., `wallet.seed`, `*.private_key`, `headers.authorization`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JsonPathRule {
    pub path: String,
    pub placeholder: String,
}

/// Errors returned when constructing a [`crate::Redactor`] from invalid configuration.
#[derive(Debug, Error)]
pub enum RedactError {
    #[error("invalid custom regex rule '{name}': {source}")]
    InvalidRegex {
        name: String,
        #[source]
        source: regex::Error,
    },

    #[error("invalid JSON path rule '{path}': {reason}")]
    InvalidJsonPath { path: String, reason: String },

    #[error("{0}")]
    InvalidScrubExample(String),
}

/// Configuration for [`crate::Redactor`].
///
/// `Default::default()` enables all built-in secret and PII detectors with stage `"ingress"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RedactorConfig {
    /// Pipeline stage label recorded in `RedactionSummary::stages`
    /// (e.g., `"local_ingress"`, `"hub_ingress"`, `"ingress"`).
    #[serde(default = "default_stage")]
    pub stage: String,

    /// Detect PEM private key blocks (`-----BEGIN ... PRIVATE KEY-----`).
    #[serde(default = "default_true")]
    pub detect_pem_keys: bool,

    /// Detect EVM private keys (`0x` + 64 hex) except under clearly public hash JSON keys.
    #[serde(default = "default_true")]
    pub detect_evm_keys: bool,

    /// Detect Solana private keys (64-byte `[u8; 64]` arrays and contextual 87–88 char base58 keys).
    #[serde(default = "default_true")]
    pub detect_solana_keys: bool,

    /// Detect Bitcoin WIF private keys (`[5KL]` + 50–51 base58 chars).
    #[serde(default = "default_true")]
    pub detect_btc_wif_keys: bool,

    /// Detect BIP-39 mnemonic seed phrases (12, 15, 18, 21, or 24 consecutive lowercase BIP-39 words).
    #[serde(default = "default_true")]
    pub detect_seed_phrases: bool,

    /// Detect JWTs, Bearer tokens, and known API key prefixes.
    #[serde(default = "default_true")]
    pub detect_api_keys: bool,

    /// Detect RPC URLs with embedded keys/credentials and secret query parameters.
    #[serde(default = "default_true")]
    pub detect_rpc_urls: bool,

    /// Detect PII (email addresses, US SSNs, Luhn-validated credit card numbers).
    #[serde(default = "default_true")]
    pub detect_pii: bool,

    /// Fallback-redact non-empty string values under sensitive JSON field names.
    #[serde(default = "default_true")]
    pub detect_sensitive_fields: bool,

    /// Additional user-configured regex redaction rules.
    #[serde(default)]
    pub custom_regex_rules: Vec<CustomRedactionRule>,

    /// Additional user-configured JSON path redaction rules.
    #[serde(default)]
    pub custom_json_path_rules: Vec<JsonPathRule>,

    /// Sensitive JSON key names (matched case-insensitively with `_` and `-` stripped).
    #[serde(default = "default_sensitive_field_names")]
    pub sensitive_field_names: Vec<String>,
}

impl Default for RedactorConfig {
    fn default() -> Self {
        Self {
            stage: default_stage(),
            detect_pem_keys: true,
            detect_evm_keys: true,
            detect_solana_keys: true,
            detect_btc_wif_keys: true,
            detect_seed_phrases: true,
            detect_api_keys: true,
            detect_rpc_urls: true,
            detect_pii: true,
            detect_sensitive_fields: true,
            custom_regex_rules: Vec::new(),
            custom_json_path_rules: Vec::new(),
            sensitive_field_names: default_sensitive_field_names(),
        }
    }
}

/// Returns the default list of normalized sensitive JSON field names.
pub fn default_sensitive_field_names() -> Vec<String> {
    vec![
        "privatekey".to_string(),
        "privkey".to_string(),
        "seedphrase".to_string(),
        "mnemonic".to_string(),
        "secretkey".to_string(),
        "apikey".to_string(),
        "accesstoken".to_string(),
        "refreshtoken".to_string(),
        "password".to_string(),
        "passwd".to_string(),
        "authorization".to_string(),
        "clientsecret".to_string(),
        "apisecret".to_string(),
        "signingkey".to_string(),
        "walletsecret".to_string(),
    ]
}

fn default_stage() -> String {
    "ingress".to_string()
}

fn default_true() -> bool {
    true
}
