//! High-speed secret & PII redaction engine for FailureMode.
//!
//! Enforces the compile-time security boundary:
//! `UnredactedRun -> Redactor::scrub() -> RedactedRun`
//! as well as Hub defense-in-depth scrubbing via `Redactor::rescrub()`.

mod admin_rules;
mod binary;
pub mod bip39;
mod bip39_words;
mod config;
mod detectors;
mod encoded;
mod names;
mod pii;
mod redactor;
mod rules;
mod shorten;

pub use config::{
    default_sensitive_field_names, CustomRedactionRule, JsonPathRule, RedactError, RedactorConfig,
};
pub use detectors::{
    is_valid_luhn, PLACEHOLDER_API_KEY, PLACEHOLDER_BEARER_TOKEN, PLACEHOLDER_BTC_WIF_KEY,
    PLACEHOLDER_CREDIT_CARD, PLACEHOLDER_EMAIL, PLACEHOLDER_EVM_PRIVKEY, PLACEHOLDER_JWT,
    PLACEHOLDER_PEM_PRIVKEY, PLACEHOLDER_RPC_KEY, PLACEHOLDER_SENSITIVE_FIELD,
    PLACEHOLDER_SOLANA_PRIVKEY, PLACEHOLDER_SSN, PLACEHOLDER_URL_CREDENTIALS,
};
pub use admin_rules::derive_scrub_rule;
pub use bip39::PLACEHOLDER_SEED_PHRASE;
pub use detectors::is_builtin_sensitive_field_name;
pub use encoded::PLACEHOLDER_ENCODED_SECRET;
pub use pii::{PLACEHOLDER_ADDRESS, PLACEHOLDER_IBAN, PLACEHOLDER_PHONE, PLACEHOLDER_USER};
pub use binary::{strip_binary, strip_binary_from_run, strip_binary_text, BinaryStats};
pub use redactor::Redactor;
pub use shorten::{shorten_parts_to_fit, shorten_run_to_fit};
pub use rules::{PLACEHOLDER_BASIC_AUTH, PLACEHOLDER_HD_WALLET_KEY};
