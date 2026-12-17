use fm_core::{RunIdentity, RunStatus, Span, SpanError, SpanKind, SpanStatus, UnredactedRun};
use fm_redact::{
    derive_scrub_rule, CustomRedactionRule, JsonPathRule, RedactError, Redactor, RedactorConfig,
    PLACEHOLDER_API_KEY,
    PLACEHOLDER_BEARER_TOKEN, PLACEHOLDER_BTC_WIF_KEY, PLACEHOLDER_CREDIT_CARD, PLACEHOLDER_EMAIL,
    PLACEHOLDER_EVM_PRIVKEY, PLACEHOLDER_JWT, PLACEHOLDER_PEM_PRIVKEY, PLACEHOLDER_RPC_KEY,
    PLACEHOLDER_SEED_PHRASE, PLACEHOLDER_SENSITIVE_FIELD, PLACEHOLDER_SOLANA_PRIVKEY,
    PLACEHOLDER_SSN, PLACEHOLDER_URL_CREDENTIALS,
};
use serde_json::{json, Map, Value};

const TEST_EVM_PRIVKEY: &str =
    "0x4c0883a69102937d6231471b5dbb6204fe5129617082792ae468d01a3f362318";
const TEST_EVM_PRIVKEY_2: &str =
    "0xabcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789";
const TEST_EVM_ADDR: &str = "0x742d35Cc6634C0532925a3b844Bc454e4438f44e";
const TEST_PUBLIC_TX_HASH: &str =
    "0x9fc76417374aa880d4449a1f7f31ec597f00b1f6f3dd2d66f4c9c6c445836d8b";
const TEST_SOLANA_B58_PRIVKEY: &str =
    "5MaiiCavjCmn9Hs1o3eznqDEhRwxo7pXiAYez7keQUviUkauRiTMD8DrESdrNjN8zd9mTmVhRvBJeg5vhyvgrAhG";
const TEST_SOLANA_B58_TX_SIG: &str =
    "5VERv8NMvzbJMEkV8xnrLkEaWRtSz9CosKDYjCJjBRnbJLgp8uirBgmQpjKhoR4tjF3ZpRzrFmBV6UjKdiSZkQUW";
const TEST_BTC_WIF_UNCOMPRESSED: &str = "5HueCGU8rMjxEXxiPuD5BDku4MkFqeZyd4dZ1jvhTVqvbTLvyTJ";
const TEST_BTC_WIF_COMPRESSED_K: &str = "KwDiBf89QgGbjEhKnhXJuH7LrciVrZi3qYjgd9M7rFU73sVHnoWn";
const TEST_BTC_WIF_COMPRESSED_L: &str = "L5oLkpV3aqBjhki6LmvChTCV6odsp4SXM6FfU2Gppt5kFLaHLuZ9";
const TEST_JWT: &str =
    "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxMjM0NTY3ODkwIiwibmFtZSI6IkFsaWNlIn0.SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c";
const TEST_SEED_12: &str =
    "abandon ability able about above absent absorb abstract absurd abuse access accident";
const TEST_SEED_LEGAL: &str =
    "legal winner thank year wave sausage worth useful legal winner thank yellow";
const TEST_SEED_LEGACY_WITCH: &str =
    "witch collapse practice feed shame open despair creek road again ice least";
const TEST_SEED_24_ZOO: &str =
    "zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo wrong";

fn sample_solana_bytes() -> Vec<u8> {
    (0u8..64u8).map(|i| i.wrapping_mul(3).wrapping_add(17)).collect()
}

fn make_span(run: &UnredactedRun, id: &str, name: &str) -> Span {
    Span {
        id: id.to_string(),
        parent_id: None,
        name: name.to_string(),
        kind: SpanKind::Tool,
        started_at: run.started_at,
        ended_at: run.ended_at,
        status: SpanStatus::Ok,
        input: None,
        output: None,
        attributes: Map::new(),
        error: None,
    }
}

#[test]
fn redactor_is_send_and_sync() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<Redactor>();
    assert_send_sync::<RedactorConfig>();
}

#[test]
fn pem_private_keys_redacted_and_public_keys_preserved() {
    let redactor = Redactor::default_strict();
    let rsa_pem = "-----BEGIN RSA PRIVATE KEY-----\nMIIEpAIBAAKCAQEA1234567890abcdef\n-----END RSA PRIVATE KEY-----";
    let ec_pem = "-----BEGIN EC PRIVATE KEY-----\nMHcCAQEEIPfakekeybody123456\n-----END EC PRIVATE KEY-----";
    let openssh_pem = "-----BEGIN OPENSSH PRIVATE KEY-----\nb3BlbnNzaC1rZXktdjEAAAA=\n-----END OPENSSH PRIVATE KEY-----";
    let pkcs8_pem = "-----BEGIN PRIVATE KEY-----\nMIIEvQIBADANBgkqhkiG9w0BAQEF\n-----END PRIVATE KEY-----";
    let pub_pem = "-----BEGIN PUBLIC KEY-----\nMIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8A\n-----END PUBLIC KEY-----";

    for secret_pem in [rsa_pem, ec_pem, openssh_pem, pkcs8_pem] {
        let (scrubbed, summary) = redactor.scrub_str(&format!("key:\n{secret_pem}\ndone"));
        assert_eq!(scrubbed, format!("key:\n{PLACEHOLDER_PEM_PRIVKEY}\ndone"));
        assert_eq!(summary.secrets_scrubbed, 1);
        assert!(summary.categories.contains(&"PEM_PRIVKEY".to_string()));
        assert!(!scrubbed.contains("MIIE"));
        assert!(!scrubbed.contains("MHcC"));
        assert!(!scrubbed.contains("b3Blbn"));
    }

    let (pub_out, pub_summary) = redactor.scrub_str(pub_pem);
    assert_eq!(pub_out, pub_pem);
    assert_eq!(pub_summary.secrets_scrubbed, 0);
}

#[test]
fn evm_private_keys_redacted_while_public_hashes_and_addresses_preserved() {
    let redactor = Redactor::default_strict();

    // Free text: 64-hex key redacted, 40-hex address preserved.
    let text = format!("Signed from {TEST_EVM_ADDR} using key {TEST_EVM_PRIVKEY}");
    let (out, summary) = redactor.scrub_str(&text);
    assert_eq!(
        out,
        format!("Signed from {TEST_EVM_ADDR} using key {PLACEHOLDER_EVM_PRIVKEY}")
    );
    assert_eq!(summary.secrets_scrubbed, 1);
    assert!(!out.contains(TEST_EVM_PRIVKEY));

    // JSON object: public hash keys preserve direct 0x+64 hex, all other keys redact it.
    let payload = json!({
        "tx_hash": TEST_PUBLIC_TX_HASH,
        "txHash": TEST_PUBLIC_TX_HASH,
        "transaction_hash": TEST_PUBLIC_TX_HASH,
        "block_hash": TEST_PUBLIC_TX_HASH,
        "prev_hash": TEST_PUBLIC_TX_HASH,
        "parent_hash": TEST_PUBLIC_TX_HASH,
        "merkle_root": TEST_PUBLIC_TX_HASH,
        "hash": TEST_PUBLIC_TX_HASH,
        "address": TEST_EVM_ADDR,
        "private_key": TEST_EVM_PRIVKEY,
        "key": TEST_EVM_PRIVKEY,
        "secret": TEST_EVM_PRIVKEY,
        "raw": TEST_EVM_PRIVKEY,
        "message": format!("leaked {TEST_EVM_PRIVKEY} in log"),
        "tx_hash_not_direct": format!("tx_hash with leaked key {TEST_EVM_PRIVKEY}")
    });

    let (scrubbed, summary) = redactor.scrub_json(&payload);
    assert_eq!(scrubbed["tx_hash"], TEST_PUBLIC_TX_HASH);
    assert_eq!(scrubbed["txHash"], TEST_PUBLIC_TX_HASH);
    assert_eq!(scrubbed["transaction_hash"], TEST_PUBLIC_TX_HASH);
    assert_eq!(scrubbed["block_hash"], TEST_PUBLIC_TX_HASH);
    assert_eq!(scrubbed["prev_hash"], TEST_PUBLIC_TX_HASH);
    assert_eq!(scrubbed["parent_hash"], TEST_PUBLIC_TX_HASH);
    assert_eq!(scrubbed["merkle_root"], TEST_PUBLIC_TX_HASH);
    // Block explorers and JSON-RPC return transaction hashes under a bare `"hash"`, so it is kept.
    assert_eq!(scrubbed["hash"], TEST_PUBLIC_TX_HASH);
    assert_eq!(scrubbed["address"], TEST_EVM_ADDR);

    assert_eq!(scrubbed["private_key"], PLACEHOLDER_EVM_PRIVKEY);
    assert_eq!(scrubbed["key"], PLACEHOLDER_EVM_PRIVKEY);
    assert_eq!(scrubbed["secret"], PLACEHOLDER_EVM_PRIVKEY);
    assert_eq!(scrubbed["raw"], PLACEHOLDER_EVM_PRIVKEY);
    assert_eq!(
        scrubbed["message"],
        format!("leaked {PLACEHOLDER_EVM_PRIVKEY} in log")
    );
    assert_eq!(
        scrubbed["tx_hash_not_direct"],
        format!("tx_hash with leaked key {PLACEHOLDER_EVM_PRIVKEY}")
    );
    assert_eq!(summary.secrets_scrubbed, 6);
    assert!(!scrubbed.to_string().contains(TEST_EVM_PRIVKEY));

    // Free text stuffed inside `tx_hash` must still be scrubbed.
    let sneaky = json!({
        "tx_hash": format!("actually my key is {TEST_EVM_PRIVKEY}")
    });
    let (scrubbed_sneaky, sneaky_summary) = redactor.scrub_json(&sneaky);
    assert_eq!(
        scrubbed_sneaky["tx_hash"],
        format!("actually my key is {PLACEHOLDER_EVM_PRIVKEY}")
    );
    assert_eq!(sneaky_summary.secrets_scrubbed, 1);
}

#[test]
fn solana_private_keys_redacted_without_touching_signatures_or_metrics() {
    let redactor = Redactor::default_strict();
    let sol_bytes = sample_solana_bytes();
    let sol_bytes_str = format!("{sol_bytes:?}");

    let payload = json!({
        "keypair_bytes": sol_bytes,
        "solana_private_key": TEST_SOLANA_B58_PRIVKEY,
        "secret_key": TEST_SOLANA_B58_PRIVKEY,
        "key": TEST_SOLANA_B58_PRIVKEY,
        "log_line": format!("loaded SOLANA_PRIVATE_KEY={TEST_SOLANA_B58_PRIVKEY} and raw={sol_bytes_str}"),
        "signature": TEST_SOLANA_B58_TX_SIG,
        "tx_signature": TEST_SOLANA_B58_TX_SIG,
        "tx_log": format!("Confirmed tx signature: {TEST_SOLANA_B58_TX_SIG}"),
        "short_metrics": [1, 2, 3, 4, 5],
        "non_byte_64": (0..64).map(|i| i + 300).collect::<Vec<u32>>(),
        "array_63": (0..63).collect::<Vec<u8>>(),
        "array_65": (0..65).collect::<Vec<u8>>()
    });

    let (scrubbed, summary) = redactor.scrub_json(&payload);
    assert_eq!(scrubbed["keypair_bytes"], PLACEHOLDER_SOLANA_PRIVKEY);
    assert_eq!(scrubbed["solana_private_key"], PLACEHOLDER_SOLANA_PRIVKEY);
    assert_eq!(scrubbed["secret_key"], PLACEHOLDER_SOLANA_PRIVKEY);
    assert_eq!(scrubbed["key"], PLACEHOLDER_SOLANA_PRIVKEY);
    assert_eq!(
        scrubbed["log_line"],
        format!("loaded SOLANA_PRIVATE_KEY={PLACEHOLDER_SOLANA_PRIVKEY} and raw={PLACEHOLDER_SOLANA_PRIVKEY}")
    );
    assert_eq!(summary.secrets_scrubbed, 6);
    assert!(summary.categories.contains(&"SOLANA_PRIVKEY".to_string()));
    assert!(!scrubbed.to_string().contains(TEST_SOLANA_B58_PRIVKEY));

    // Public signatures and non-keypair arrays preserved intact.
    assert_eq!(scrubbed["signature"], TEST_SOLANA_B58_TX_SIG);
    assert_eq!(scrubbed["tx_signature"], TEST_SOLANA_B58_TX_SIG);
    assert_eq!(
        scrubbed["tx_log"],
        format!("Confirmed tx signature: {TEST_SOLANA_B58_TX_SIG}")
    );
    assert_eq!(scrubbed["short_metrics"], json!([1, 2, 3, 4, 5]));
    assert_eq!(scrubbed["non_byte_64"].as_array().unwrap().len(), 64);
    assert_eq!(scrubbed["array_63"].as_array().unwrap().len(), 63);
    assert_eq!(scrubbed["array_65"].as_array().unwrap().len(), 65);
}

#[test]
fn bitcoin_wif_keys_redacted() {
    let redactor = Redactor::default_strict();
    for wif in [
        TEST_BTC_WIF_UNCOMPRESSED,
        TEST_BTC_WIF_COMPRESSED_K,
        TEST_BTC_WIF_COMPRESSED_L,
    ] {
        let (out, summary) = redactor.scrub_str(&format!("wif={wif}"));
        assert_eq!(out, format!("wif={PLACEHOLDER_BTC_WIF_KEY}"));
        assert_eq!(summary.secrets_scrubbed, 1);
        assert!(summary.categories.contains(&"BTC_WIF_KEY".to_string()));
        assert!(!out.contains(wif));
    }
}

#[test]
fn bip39_seed_phrases_redacted_across_all_standard_lengths() {
    let redactor = Redactor::default_strict();

    let phrase_15 = "abandon ability able about above absent absorb abstract absurd abuse access accident account accuse achieve";
    let phrase_18 = "gravity machine north sort system female filter attitude volume fold club stay feature office ecology stable narrow fog";
    let phrase_21 = "abandon ability able about above absent absorb abstract absurd abuse access accident account accuse achieve acid acoustic acquire across act action";

    for phrase in [
        TEST_SEED_12,
        TEST_SEED_LEGAL,
        TEST_SEED_LEGACY_WITCH,
        phrase_15,
        phrase_18,
        phrase_21,
        TEST_SEED_24_ZOO,
    ] {
        let wrapped = format!("Backup phrase: \"{phrase}\". Do not share!");
        let (out, summary) = redactor.scrub_str(&wrapped);
        assert_eq!(
            out,
            format!("Backup phrase: \"{PLACEHOLDER_SEED_PHRASE}\". Do not share!")
        );
        assert_eq!(summary.secrets_scrubbed, 1);
        assert!(summary.categories.contains(&"SEED_PHRASE".to_string()));
        assert!(!out.contains(phrase));
    }

    // Preceded directly by another lowercase BIP-39 word ("seed") without punctuation must still redact with zero leakage.
    let prefixed = format!("use seed {TEST_SEED_12}");
    let (out, summary) = redactor.scrub_str(&prefixed);
    assert_eq!(out, PLACEHOLDER_SEED_PHRASE);
    assert_eq!(summary.secrets_scrubbed, 1);
    assert!(!out.contains("abandon"));
    assert!(!out.contains("accident"));

    // 11 consecutive BIP-39 words should NOT trigger false positive.
    let eleven = "abandon ability able about above absent absorb abstract absurd abuse access";
    let (out, summary) = redactor.scrub_str(eleven);
    assert_eq!(out, eleven);
    assert_eq!(summary.secrets_scrubbed, 0);
}

#[test]
fn jwts_bearer_tokens_and_all_api_key_prefixes_redacted() {
    let redactor = Redactor::default_strict();

    let (jwt_out, jwt_sum) = redactor.scrub_str(&format!("token={TEST_JWT}"));
    assert_eq!(jwt_out, format!("token={PLACEHOLDER_JWT}"));
    assert_eq!(jwt_sum.secrets_scrubbed, 1);
    assert!(jwt_sum.categories.contains(&"JWT".to_string()));

    // An unsigned token with a tiny payload: {"alg":"none"} . {"a":1} . a short last part.
    for short in ["eyJhbGciOiJub25lIn0.eyJhIjoxfQ.x", "eyJhbGciOiJub25lIn0.eyJhIjoxfQ."] {
        let (out, sum) = redactor.scrub_str(&format!("use {short} here"));
        assert_eq!(out, format!("use {PLACEHOLDER_JWT} here"), "{short}");
        assert_eq!(sum.secrets_scrubbed, 1);
    }
    // Text that only mentions the prefix, or has dotted numbers, is left alone.
    for prose in ["Tokens start with eyJ. Version 1.2.3.", "see eyJ.example.org", "eyJabc.def.ghi"] {
        assert_eq!(redactor.scrub_str(prose).0, prose, "{prose}");
    }

    let (bearer_out, bearer_sum) =
        redactor.scrub_str("Authorization: Bearer opaque_secret_token_987654321");
    assert_eq!(bearer_out, format!("Authorization: {PLACEHOLDER_BEARER_TOKEN}"));
    assert_eq!(bearer_sum.secrets_scrubbed, 1);
    assert!(bearer_sum.categories.contains(&"BEARER_TOKEN".to_string()));

    let (bearer_jwt_out, bearer_jwt_sum) =
        redactor.scrub_str(&format!("Authorization: Bearer {TEST_JWT}"));
    assert_eq!(bearer_jwt_out, format!("Authorization: Bearer {PLACEHOLDER_JWT}"));
    assert_eq!(bearer_jwt_sum.secrets_scrubbed, 1);
    assert!(!bearer_jwt_out.contains(TEST_JWT));

    let api_keys = [
        "sk-ant-api03-abcdefghij1234567890_XYZ",
        "sk-proj-1234567890abcdefghijKLMN",
        "sk-live-1234567890abcdefghijKLMN",
        "sk-test-1234567890abcdefghijKLMN",
        "sk-1234567890abcdefghijKLMNOP",
        "sk_live_51NxYzAbCdEfGhIjKlMnOpQr",
        "sk_test_51NxYzAbCdEfGhIjKlMnOpQr",
        "ghp_1234567890abcdefghijKLMNOPQR",
        "gho_1234567890abcdefghijKLMNOPQR",
        "github_pat_11ABCDEFG0123456789_abcdefghijklmnop",
        "AKIAIOSFODNN7EXAMPLE",
        "xoxb-1234567890-abcdefghij",
        "xoxp-1234567890-abcdefghij",
        "xoxa-1234567890-abcdefghij",
        "xoxr-1234567890-abcdefghij",
        "xoxs-1234567890-abcdefghij",
        "AIzaSyDaGmWKa4JsXZ-HjGw7ISLn_3namBGqeZx",
        "fm_live_9a8b7c6d5e4f3a2b1c0d",
        "fm_local_9a8b7c6d5e4f3a2b1c0d",
        "fm_sync_9a8b7c6d5e4f3a2b1c0d",
    ];

    for key in api_keys {
        let (out, summary) = redactor.scrub_str(&format!("key={key}"));
        assert_eq!(out, format!("key={PLACEHOLDER_API_KEY}"), "failed for {key}");
        assert_eq!(summary.secrets_scrubbed, 1, "count failed for {key}");
        assert!(summary.categories.contains(&"API_KEY".to_string()));
        assert!(!out.contains(key));
    }

    // Must not false-positive on normal identifiers containing "sk-".
    let safe_id = "task-project-abcdefghijklmnopqrstuv";
    let (safe_out, safe_sum) = redactor.scrub_str(safe_id);
    assert_eq!(safe_out, safe_id);
    assert_eq!(safe_sum.secrets_scrubbed, 0);
}

#[test]
fn rpc_urls_and_url_credentials_redacted_preserving_host() {
    let redactor = Redactor::default_strict();

    let (alchemy, sum) =
        redactor.scrub_str("https://eth-mainnet.g.alchemy.com/v2/demo_alchemy_secret_999");
    assert_eq!(
        alchemy,
        format!("https://eth-mainnet.g.alchemy.com/v2/{PLACEHOLDER_RPC_KEY}")
    );
    assert_eq!(sum.secrets_scrubbed, 1);

    let (infura, sum) =
        redactor.scrub_str("https://mainnet.infura.io/v3/0123456789abcdef0123456789abcdef");
    assert_eq!(
        infura,
        format!("https://mainnet.infura.io/v3/{PLACEHOLDER_RPC_KEY}")
    );
    assert_eq!(sum.secrets_scrubbed, 1);

    let (quiknode, sum) = redactor.scrub_str(
        "https://cool-frost.quiknode.pro/a1b2c3d4e5f6a1b2c3d4e5f6a1b2c3d4e5f6a1b2/",
    );
    assert_eq!(
        quiknode,
        format!("https://cool-frost.quiknode.pro/{PLACEHOLDER_RPC_KEY}/")
    );
    assert_eq!(sum.secrets_scrubbed, 1);

    let (query, sum) = redactor.scrub_str(
        "https://rpc.example.com/eth?api_key=super_secret_1&limit=25&token=tok_xyz&secret=s3cr3t",
    );
    assert_eq!(
        query,
        format!(
            "https://rpc.example.com/eth?api_key={PLACEHOLDER_RPC_KEY}&limit=25&token={PLACEHOLDER_RPC_KEY}&secret={PLACEHOLDER_RPC_KEY}"
        )
    );
    assert_eq!(sum.secrets_scrubbed, 3);

    let (basic, sum) = redactor.scrub_str("https://alice:hunter2@rpc.internal.example.com/v1");
    assert_eq!(
        basic,
        format!("https://{PLACEHOLDER_URL_CREDENTIALS}@rpc.internal.example.com/v1")
    );
    assert_eq!(sum.secrets_scrubbed, 1);
    assert!(sum.categories.contains(&"URL_CREDENTIALS".to_string()));
    assert!(!basic.contains("hunter2"));
    assert!(!basic.contains("alice"));

    // Combined basic-auth credentials + Alchemy key + secret query param in one URL.
    let (combined, sum) = redactor
        .scrub_str("https://user:pass@eth-mainnet.g.alchemy.com/v2/secretKey42?token=tok999");
    assert_eq!(
        combined,
        format!(
            "https://{PLACEHOLDER_URL_CREDENTIALS}@eth-mainnet.g.alchemy.com/v2/{PLACEHOLDER_RPC_KEY}?token={PLACEHOLDER_RPC_KEY}"
        )
    );
    assert_eq!(sum.secrets_scrubbed, 3);
}

#[test]
fn pii_email_ssn_and_luhn_credit_cards() {
    let redactor = Redactor::default_strict();

    let (email_out, sum) = redactor.scrub_str("Contact alice.smith+ops@company.co.uk for help");
    assert_eq!(email_out, format!("Contact {PLACEHOLDER_EMAIL} for help"));
    assert_eq!(sum.secrets_scrubbed, 1);
    assert!(sum.categories.contains(&"EMAIL".to_string()));

    let (ssn_out, sum) = redactor.scrub_str("SSN is 123-45-6789 on file");
    assert_eq!(ssn_out, format!("SSN is {PLACEHOLDER_SSN} on file"));
    assert_eq!(sum.secrets_scrubbed, 1);
    assert!(sum.categories.contains(&"SSN".to_string()));

    // Luhn-valid credit cards in multiple formats.
    for cc in [
        "4111111111111111",
        "4111 1111 1111 1111",
        "4111-1111-1111-1111",
        "3782 822463 10005",
        "3782-822463-10005",
        "6011-1111-1111-1117",
        "5500 0000 0000 0004",
        "4000000000006",
    ] {
        let (cc_out, cc_sum) = redactor.scrub_str(&format!("charged {cc} ok"));
        assert_eq!(
            cc_out,
            format!("charged {PLACEHOLDER_CREDIT_CARD} ok"),
            "failed for {cc}"
        );
        assert_eq!(cc_sum.secrets_scrubbed, 1);
        assert!(cc_sum.categories.contains(&"CREDIT_CARD".to_string()));
    }

    // Invalid Luhn, Unix timestamps, floats, dates, UUIDs, and phone numbers are NOT redacted.
    let safe_numbers = "bad=4111-1111-1111-1112 ts=1700000000000 us=1765285440000000 zeros=0000000000000000 float=0.4111111111111111 date=2026-12-09 130400 uuid=550e8400-e29b-41d4-a716-446655440000 ticket=555-123-4567";
    let (safe_out, safe_sum) = redactor.scrub_str(safe_numbers);
    assert_eq!(safe_out, safe_numbers);
    assert_eq!(safe_sum.secrets_scrubbed, 0);
}

#[test]
fn sensitive_json_keys_apply_fallback_after_specific_detectors() {
    let redactor = Redactor::default_strict();

    let payload = json!({
        "private_key": TEST_EVM_PRIVKEY,
        "priv-key": "custom-non-hex-key-material",
        "SEED_PHRASE": TEST_SEED_12,
        "mnemonic": "my custom non-bip39 recovery words",
        "secret_key": "raw-hmac-secret",
        "api-key": "custom-unprefixed-api-key",
        "accessToken": "opaque-access-token",
        "refresh_token": "opaque-refresh-token",
        "password": "super-secret-password",
        "passwd": "legacy-password",
        "Authorization": "Basic dXNlcjpwYXNz",
        "client_secret": "oauth-client-secret",
        "signing_key": "ed25519-signing-material",
        "wallet_secret": "vault-unlock-code",
        "http.request.header.authorization": "Basic YWRtaW46MTIzNA==",
        "empty_password": "",
        "password_empty": "",
        "password_policy": "min-12-chars",
        "public_name": "wallet-agent"
    });

    let (scrubbed, summary) = redactor.scrub_json(&payload);

    // Specific placeholders win over generic SENSITIVE_FIELD.
    assert_eq!(scrubbed["private_key"], PLACEHOLDER_EVM_PRIVKEY);
    assert_eq!(scrubbed["SEED_PHRASE"], PLACEHOLDER_SEED_PHRASE);

    // Generic fallback catches opaque values under sensitive keys.
    for k in [
        "priv-key",
        "mnemonic",
        "secret_key",
        "api-key",
        "accessToken",
        "refresh_token",
        "password",
        "passwd",
        "Authorization",
        "client_secret",
        "signing_key",
        "wallet_secret",
        "http.request.header.authorization",
    ] {
        assert_eq!(
            scrubbed[k], PLACEHOLDER_SENSITIVE_FIELD,
            "expected SENSITIVE_FIELD for key {k}"
        );
    }

    // Empty strings and non-sensitive keys are untouched.
    assert_eq!(scrubbed["password_empty"], "");
    assert_eq!(scrubbed["password_policy"], "min-12-chars");
    assert_eq!(scrubbed["public_name"], "wallet-agent");
    assert!(summary.categories.contains(&"EVM_PRIVKEY".to_string()));
    assert!(summary.categories.contains(&"SEED_PHRASE".to_string()));
    assert!(summary.categories.contains(&"SENSITIVE_FIELD".to_string()));
    assert_eq!(summary.secrets_scrubbed, 15);
}

#[test]
fn zero_leakage_across_every_run_field() {
    let redactor = Redactor::with_stage("local_ingress");
    let sol_bytes = sample_solana_bytes();
    let pem = "-----BEGIN EC PRIVATE KEY-----\nMHcCAQEEIFakeSuperSecretPemPayload\n-----END EC PRIVATE KEY-----";
    let openai_key = "sk-proj-ZeroLeakageOpenAIKey1234567890";
    let anthropic_key = "sk-ant-api03-ZeroLeakageAnthropic123456";
    let fm_key = "fm_live_ZeroLeakageFailureModeKey99";
    let bearer_secret = "ZeroLeakageBearerOpaqueSecret987654";
    let basic_pass = "ZeroLeakageDbPass99";
    let rpc_secret = "ZeroLeakageAlchemyRpcKey77";
    let query_secret = "ZeroLeakageQuerySecret88";
    let wallet_secret = "ZeroLeakageWalletVaultSecret";
    let email = "ceo.zero.leak@acme-corp.io";
    let ssn = "987-65-4321";
    let cc = "4532-0151-1283-0366";

    let mut run = UnredactedRun::new(RunIdentity::local("finance", "alice", "treasury-agent"));
    run.status = RunStatus::Ok;
    run.output_item_count = Some(42);
    run.token_count = Some(1337);
    run.mission_override = Some(format!(
        "Transfer funds using {anthropic_key} and notify {email}"
    ));

    run.attributes.insert(
        "wallet_secret".into(),
        Value::String(wallet_secret.to_string()),
    );
    run.attributes.insert(
        "rpc_url".into(),
        Value::String(format!("https://eth-mainnet.g.alchemy.com/v2/{rpc_secret}")),
    );
    run.attributes
        .insert("environment".into(), Value::String("production".into()));

    let mut span = make_span(&run, "span-1", &format!("tool.call.{openai_key}"));
    span.input = Some(json!({
        "signer_key": TEST_EVM_PRIVKEY,
        "seed": TEST_SEED_12,
        "sol_keypair": sol_bytes,
        "endpoint": format!("https://rpc.example.com/v1?api_key={query_secret}")
    }));
    span.output = Some(json!({
        "jwt": TEST_JWT,
        "btc_wif": TEST_BTC_WIF_COMPRESSED_K,
        "solana_private_key": TEST_SOLANA_B58_PRIVKEY,
        "card": cc,
        "tx_hash": TEST_PUBLIC_TX_HASH,
        "recipient": TEST_EVM_ADDR,
        "latency_ms": 184
    }));
    span.attributes.insert("pem".into(), Value::String(pem.into()));
    span.attributes.insert(
        "db_url".into(),
        Value::String(format!("postgres://admin:{basic_pass}@db.internal:5432/prod")),
    );
    span.attributes.insert(
        "tx_hash".into(),
        Value::String(TEST_PUBLIC_TX_HASH.into()),
    );
    span.error = Some(SpanError {
        message: format!(
            "HTTP 401 with Bearer {bearer_secret} for {email} ssn {ssn}"
        ),
        code: Some(format!("AUTH_FAIL_{fm_key}")),
        http_status: Some(401),
    });
    run.spans.push(span);

    run.final_output = json!({
        "status": "completed",
        "recipient": TEST_EVM_ADDR,
        "tx_hash": TEST_PUBLIC_TX_HASH,
        "leaked_privkey": TEST_EVM_PRIVKEY_2,
        "leaked_seed": TEST_SEED_LEGACY_WITCH,
        "items_processed": 42,
        "success_rate": 0.995
    });

    let redacted = redactor.scrub(run);
    let serialized = serde_json::to_string(&redacted).expect("serialize RedactedRun");

    // ZERO LEAKAGE assertions across the entire serialized RedactedRun!
    for secret in [
        "MHcCAQEEIFakeSuperSecretPemPayload",
        openai_key,
        anthropic_key,
        fm_key,
        bearer_secret,
        basic_pass,
        rpc_secret,
        query_secret,
        wallet_secret,
        email,
        ssn,
        cc,
        TEST_EVM_PRIVKEY,
        TEST_EVM_PRIVKEY_2,
        TEST_SOLANA_B58_PRIVKEY,
        TEST_BTC_WIF_COMPRESSED_K,
        TEST_JWT,
        TEST_SEED_12,
        TEST_SEED_LEGACY_WITCH,
        "[17,20,23,26,29",
    ] {
        assert!(
            !serialized.contains(secret),
            "SECRET LEAKED into RedactedRun: {secret}\nserialized={serialized}"
        );
    }

    // Verify preserved legitimate data.
    assert_eq!(redacted.output_item_count, Some(42));
    assert_eq!(redacted.token_count, Some(1337));
    assert_eq!(redacted.attributes["environment"], "production");
    assert_eq!(redacted.final_output["status"], "completed");
    assert_eq!(redacted.final_output["recipient"], TEST_EVM_ADDR);
    assert_eq!(redacted.final_output["tx_hash"], TEST_PUBLIC_TX_HASH);
    assert_eq!(redacted.final_output["items_processed"], 42);
    assert_eq!(redacted.final_output["success_rate"], 0.995);
    assert_eq!(redacted.spans[0].attributes["tx_hash"], TEST_PUBLIC_TX_HASH);
    assert_eq!(
        redacted.spans[0].output.as_ref().unwrap()["tx_hash"],
        TEST_PUBLIC_TX_HASH
    );
    assert_eq!(
        redacted.spans[0].output.as_ref().unwrap()["recipient"],
        TEST_EVM_ADDR
    );
    assert_eq!(
        redacted.spans[0].output.as_ref().unwrap()["latency_ms"],
        184
    );
    assert_eq!(
        redacted.spans[0].error.as_ref().unwrap().code.as_deref(),
        Some("AUTH_FAIL_[REDACTED:API_KEY]")
    );

    // Verify summary accuracy.
    assert_eq!(redacted.redaction_summary.stages, vec!["local_ingress"]);
    assert!(redacted.redaction_summary.secrets_scrubbed >= 18);
    for expected_cat in [
        "PEM_PRIVKEY",
        "EVM_PRIVKEY",
        "SOLANA_PRIVKEY",
        "BTC_WIF_KEY",
        "SEED_PHRASE",
        "JWT",
        "BEARER_TOKEN",
        "API_KEY",
        "RPC_KEY",
        "URL_CREDENTIALS",
        "EMAIL",
        "SSN",
        "CREDIT_CARD",
        "SENSITIVE_FIELD",
    ] {
        assert!(
            redacted
                .redaction_summary
                .categories
                .iter()
                .any(|c| c == expected_cat),
            "missing expected category {expected_cat} in {:?}",
            redacted.redaction_summary.categories
        );
    }
}

#[test]
fn custom_regex_and_json_path_rules_and_config_validation() {
    let config = RedactorConfig {
        stage: "custom_stage".into(),
        custom_regex_rules: vec![CustomRedactionRule {
            name: "CORP_ID".into(),
            pattern: r"CORP-[0-9]{6}".into(),
            placeholder: "[REDACTED:CORP_ID]".into(),
        }],
        custom_json_path_rules: vec![
            JsonPathRule {
                path: "wallet.seed".into(),
                placeholder: "[REDACTED:WALLET_SEED]".into(),
            },
            JsonPathRule {
                path: "*.private_key".into(),
                placeholder: "[REDACTED:WILDCARD_PRIVKEY]".into(),
            },
            JsonPathRule {
                path: "headers.authorization".into(),
                placeholder: "[REDACTED:AUTH_HEADER]".into(),
            },
            JsonPathRule {
                path: "users.*.pin".into(),
                placeholder: "[REDACTED:USER_PIN]".into(),
            },
        ],
        ..RedactorConfig::default()
    };

    // Serde round-trip on RedactorConfig, CustomRedactionRule, JsonPathRule.
    let cfg_json = serde_json::to_string(&config).unwrap();
    let cfg_roundtrip: RedactorConfig = serde_json::from_str(&cfg_json).unwrap();
    assert_eq!(cfg_roundtrip, config);

    let redactor = Redactor::new(config).expect("valid custom config");

    let payload = json!({
        "note": "Internal ticket CORP-123456 assigned",
        "wallet": {
            "seed": "non-standard-seed-material",
            "address": TEST_EVM_ADDR
        },
        "deep": {
            "nested": {
                "private_key": "raw-key-blob"
            }
        },
        "headers": {
            "Authorization": "CustomScheme abc123",
            "content-type": "application/json"
        },
        "users": [
            { "name": "alice", "pin": 4829 },
            { "name": "bob", "pin": "9012" }
        ]
    });

    let (scrubbed, summary) = redactor.scrub_json(&payload);
    assert_eq!(scrubbed["note"], "Internal ticket [REDACTED:CORP_ID] assigned");
    assert_eq!(scrubbed["wallet"]["seed"], "[REDACTED:WALLET_SEED]");
    assert_eq!(scrubbed["wallet"]["address"], TEST_EVM_ADDR);
    assert_eq!(
        scrubbed["deep"]["nested"]["private_key"],
        "[REDACTED:WILDCARD_PRIVKEY]"
    );
    assert_eq!(scrubbed["headers"]["Authorization"], "[REDACTED:AUTH_HEADER]");
    assert_eq!(scrubbed["headers"]["content-type"], "application/json");
    assert_eq!(scrubbed["users"][0]["name"], "alice");
    assert_eq!(scrubbed["users"][0]["pin"], "[REDACTED:USER_PIN]");
    assert_eq!(scrubbed["users"][1]["pin"], "[REDACTED:USER_PIN]");
    assert_eq!(summary.stages, vec!["custom_stage"]);
    assert_eq!(summary.secrets_scrubbed, 6);
    assert!(summary.categories.contains(&"CORP_ID".to_string()));
    assert!(summary.categories.contains(&"JSON_PATH".to_string()));

    // Invalid regex produces RedactError::InvalidRegex.
    let bad_regex_cfg = RedactorConfig {
        custom_regex_rules: vec![CustomRedactionRule {
            name: "broken".into(),
            pattern: "[unclosed".into(),
            placeholder: "[REDACTED:BROKEN]".into(),
        }],
        ..RedactorConfig::default()
    };
    let err = Redactor::new(bad_regex_cfg).unwrap_err();
    assert!(matches!(err, RedactError::InvalidRegex { name, .. } if name == "broken"));

    // Empty JSON path produces RedactError::InvalidJsonPath.
    let bad_path_cfg = RedactorConfig {
        custom_json_path_rules: vec![JsonPathRule {
            path: "   ".into(),
            placeholder: "[REDACTED:EMPTY]".into(),
        }],
        ..RedactorConfig::default()
    };
    let err = Redactor::new(bad_path_cfg).unwrap_err();
    assert!(matches!(err, RedactError::InvalidJsonPath { .. }));
}

#[test]
fn rescrub_is_idempotent_and_catches_new_hub_rules() {
    let local_redactor = Redactor::with_stage("local_ingress");

    let mut run = UnredactedRun::new(RunIdentity::local("ops", "bob", "sync-agent"));
    let mut span = make_span(&run, "s1", "fetch");
    span.input = Some(json!({
        "rpc": "https://eth-mainnet.g.alchemy.com/v2/local_rpc_secret_123",
        "auth": "Bearer opaque_token_abcdef123456",
        "basic": "https://user:pass@rpc.example.com/v1?api_key=qsecret",
        "org_ref": "ACME-99887766",
        "vault": {
            "badge": "8675309"
        }
    }));
    run.spans.push(span);
    run.final_output = json!({
        "private_key": TEST_EVM_PRIVKEY,
        "tx_hash": TEST_PUBLIC_TX_HASH
    });

    // Pass 1: Local ingress scrub.
    let local_redacted = local_redactor.scrub(run);
    assert_eq!(local_redacted.redaction_summary.stages, vec!["local_ingress"]);
    let count_after_local = local_redacted.redaction_summary.secrets_scrubbed;
    assert_eq!(count_after_local, 5); // alchemy + bearer + basic_auth + query_param + evm_privkey

    // Pass 2a: Rescrub with identical built-in rules at Hub -> idempotent (0 additional secrets).
    let hub_default = Redactor::with_stage("hub_ingress");
    let rescrubbed_same = hub_default.rescrub(local_redacted.clone());
    assert_eq!(
        rescrubbed_same.redaction_summary.secrets_scrubbed,
        count_after_local
    );
    assert_eq!(
        rescrubbed_same.redaction_summary.stages,
        vec!["local_ingress", "hub_ingress"]
    );
    assert_eq!(
        rescrubbed_same.spans[0].input,
        local_redacted.spans[0].input
    );

    // Pass 2b: Rescrub with stricter org-wide Hub rules -> catches newly targeted secrets & merges summaries.
    let hub_strict = Redactor::new(RedactorConfig {
        stage: "hub_ingress".into(),
        custom_regex_rules: vec![CustomRedactionRule {
            name: "ACME_SECRET".into(),
            pattern: r"ACME-\d{8}".into(),
            placeholder: "[REDACTED:ACME_SECRET]".into(),
        }],
        custom_json_path_rules: vec![JsonPathRule {
            path: "vault.badge".into(),
            placeholder: "[REDACTED:VAULT_PIN]".into(),
        }],
        ..RedactorConfig::default()
    })
    .unwrap();

    let rescrubbed_hub = hub_strict.rescrub(local_redacted);
    assert_eq!(
        rescrubbed_hub.redaction_summary.secrets_scrubbed,
        count_after_local + 2
    );
    assert_eq!(
        rescrubbed_hub.redaction_summary.stages,
        vec!["local_ingress", "hub_ingress"]
    );
    assert!(rescrubbed_hub
        .redaction_summary
        .categories
        .contains(&"EVM_PRIVKEY".to_string()));
    assert!(rescrubbed_hub
        .redaction_summary
        .categories
        .contains(&"ACME_SECRET".to_string()));
    assert!(rescrubbed_hub
        .redaction_summary
        .categories
        .contains(&"JSON_PATH".to_string()));

    let hub_input = rescrubbed_hub.spans[0].input.as_ref().unwrap();
    assert_eq!(hub_input["org_ref"], "[REDACTED:ACME_SECRET]");
    assert_eq!(hub_input["vault"]["badge"], "[REDACTED:VAULT_PIN]");
    assert_eq!(rescrubbed_hub.final_output["tx_hash"], TEST_PUBLIC_TX_HASH);
}

#[test]
fn clean_run_preserves_normal_text_addresses_hashes_and_metrics_with_zero_false_positives() {
    let redactor = Redactor::default_strict();

    let mut run = UnredactedRun::new(RunIdentity::local("eng", "carol", "research-agent"));
    run.output_item_count = Some(128);
    run.token_count = Some(4096);
    run.mission_override = Some(
        "Fetch the latest Ethereum block summary and report transaction throughput metrics."
            .to_string(),
    );

    let mut span = make_span(&run, "eth.get_block", "eth.get_block");
    span.input = Some(json!({
        "url": "https://api.example.com/v1/blocks?page=2&limit=50",
        "address": TEST_EVM_ADDR,
        "tx_hash": TEST_PUBLIC_TX_HASH,
        "block_hash": TEST_PUBLIC_TX_HASH,
        "signature": TEST_SOLANA_B58_TX_SIG
    }));
    span.output = Some(json!({
        "items": [
            { "id": "550e8400-e29b-41d4-a716-446655440000", "gas_used": 21000, "fee_eth": 0.00042 },
            { "id": "pkg@1.2.3", "timestamp_ms": 1765285440000_u64, "date": "2026-12-09" }
        ],
        "counts": [10, 20, 30, 40],
        "ok": true
    }));
    run.spans.push(span);
    run.final_output = json!({
        "summary": "Processed 128 transactions for wallet 0x742d35Cc6634C0532925a3b844Bc454e4438f44e.",
        "tx_hash": TEST_PUBLIC_TX_HASH,
        "duration_ms": 512,
        "error_rate": 0.0
    });

    let orig_spans = run.spans.clone();
    let orig_output = run.final_output.clone();
    let orig_mission = run.mission_override.clone();

    let redacted = redactor.scrub(run);
    assert_eq!(redacted.redaction_summary.secrets_scrubbed, 0);
    assert!(redacted.redaction_summary.categories.is_empty());
    assert_eq!(redacted.redaction_summary.stages, vec!["ingress"]);
    assert_eq!(redacted.spans, orig_spans);
    assert_eq!(redacted.final_output, orig_output);
    assert_eq!(redacted.mission_override, orig_mission);
}

#[test]
fn sensitive_field_arrays_scalars_and_bare_64hex_keys_redacted() {
    let redactor = Redactor::default_strict();
    let bare_hex = "ab".repeat(32);
    let payload = json!({
        "private_key": bare_hex,
        "password": ["hunter2", "backup-secret"],
        "api_secret": 994812,
        "tx_hash": TEST_PUBLIC_TX_HASH,
    });
    let (scrubbed, summary) = redactor.scrub_json(&payload);
    assert_eq!(scrubbed["private_key"], PLACEHOLDER_EVM_PRIVKEY);
    assert_eq!(scrubbed["password"], PLACEHOLDER_SENSITIVE_FIELD);
    assert_eq!(scrubbed["api_secret"], PLACEHOLDER_SENSITIVE_FIELD);
    assert_eq!(scrubbed["tx_hash"], TEST_PUBLIC_TX_HASH);
    assert_eq!(summary.secrets_scrubbed, 3);
}

#[test]
fn compound_fields_nested_json_and_known_secret_shapes() {
    let redactor = Redactor::default_strict();
    let phrase = "Abandon Ability Able About Above Absent Absorb Abstract Absurd Abuse Access Accident";
    let (seed_out, seed_sum) = redactor.scrub_str(phrase);
    assert_eq!(seed_out, PLACEHOLDER_SEED_PHRASE);
    assert!(seed_sum.categories.iter().any(|c| c == "SEED_PHRASE"));

    let payload = json!({
        "db_password": "hunter2",
        "userPassword": "hunter2",
        "password_policy": "min-12-chars",
        "session_token": "opaque-session",
        "next_page_token": "cursor_page_2_abc",
        "notes": "{\"password\":\"hunter2\",\"ok\":true}",
        "webhook": "https://hooks.slack.com/services/T0123ABCDEF/B0123ABCDEF/abcdefghijklmnopqrstuv",
        "stripe": "rk_live_51FAKErestrictedKey99",
        "signing": "whsec_FAKEexampleSigning99"
    });
    let (scrubbed, _) = redactor.scrub_json(&payload);
    assert_eq!(scrubbed["db_password"], PLACEHOLDER_SENSITIVE_FIELD);
    assert_eq!(scrubbed["userPassword"], PLACEHOLDER_SENSITIVE_FIELD);
    assert_eq!(scrubbed["password_policy"], "min-12-chars");
    assert_eq!(scrubbed["session_token"], PLACEHOLDER_SENSITIVE_FIELD);
    assert_eq!(scrubbed["next_page_token"], "cursor_page_2_abc");
    let notes = scrubbed["notes"].as_str().unwrap();
    assert!(notes.contains(PLACEHOLDER_SENSITIVE_FIELD), "{notes}");
    assert!(!notes.contains("hunter2"), "{notes}");
    assert_eq!(scrubbed["webhook"], PLACEHOLDER_API_KEY);
    assert_eq!(scrubbed["stripe"], PLACEHOLDER_API_KEY);
    assert_eq!(scrubbed["signing"], PLACEHOLDER_API_KEY);
}

#[test]
fn admin_example_becomes_a_prefix_rule_without_storing_the_example() {
    let redactor = Redactor::default_strict();
    let rule = derive_scrub_rule(
        "Payroll pin",
        "secret_example",
        "pay_live_FAKEpayrollKey99",
    )
    .expect("example derives");
    assert_eq!(rule.kind, "prefix");
    assert!(!rule.pattern.contains("FAKEpayroll"));
    assert!(!rule.summary.contains("FAKEpayroll"));
    redactor.apply_admin_rules(&[rule]);

    let (out, summary) = redactor.scrub_str("charged with pay_live_RealPayrollSecret1 today");
    assert!(out.contains("[REDACTED:CUSTOM]"), "{out}");
    assert!(!out.contains("RealPayrollSecret1"), "{out}");
    assert!(summary.secrets_scrubbed >= 1);

    let field = derive_scrub_rule("Vault", "field_name", "vault_pin").unwrap();
    redactor.apply_admin_rules(&[field]);
    let (scrubbed, _) = redactor.scrub_json(&json!({"vault_pin": "4491"}));
    assert_eq!(scrubbed["vault_pin"], PLACEHOLDER_SENSITIVE_FIELD);
}

/// The fixture that the Rust, TypeScript and Python scrubbers must all agree on.
const PARITY_FIXTURE: &str = include_str!("../../../sdks/fixtures/redaction_parity.json");

#[test]
fn shared_fixture_outputs_match_and_no_secret_survives() {
    let fixture: Value = serde_json::from_str(PARITY_FIXTURE).expect("fixture parses");
    let cases = fixture["cases"].as_array().expect("cases");
    assert!(cases.len() >= 200, "the fixture lost cases: {}", cases.len());
    let redactor = Redactor::default_strict();
    let mut failures = Vec::new();
    for case in cases {
        let id = case["id"].as_str().unwrap();
        let (output, summary) = match case["kind"].as_str().unwrap() {
            "text" => {
                let (text, summary) = redactor.scrub_str(case["input"].as_str().unwrap());
                (Value::String(text), summary)
            }
            _ => redactor.scrub_json(&case["input"]),
        };
        if output != case["expected"] {
            failures.push(format!("{id}: output differs from the fixture"));
        }
        if u64::from(summary.secrets_scrubbed) != case["count"].as_u64().unwrap() {
            failures.push(format!("{id}: counted {} secrets", summary.secrets_scrubbed));
        }
        // The fixture cannot bless a leak: a case marked `keep` must come back unchanged, and no
        // part of a secret listed under `absent` may be left in a case marked `scrub`.
        let flat = match &output {
            Value::String(text) => text.clone(),
            other => other.to_string(),
        };
        match case["expect"].as_str().unwrap() {
            "keep" => {
                if output != case["input"] {
                    failures.push(format!("{id}: an ordinary value was scrubbed"));
                }
            }
            _ => {
                for needle in case["absent"].as_array().unwrap() {
                    if flat.contains(needle.as_str().unwrap()) {
                        failures.push(format!("{id}: part of the secret is still there"));
                    }
                }
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn identity_fields_and_span_attributes_go_through_the_same_pass() {
    let redactor = Redactor::default_strict();
    let token = format!("ghp_{}", "a1B2c3D4e5F6g7H8i9J0k1L2m3N4o5P6q7R8");
    let run: UnredactedRun = serde_json::from_value(json!({
        "id": "00000000-0000-4000-8000-000000000001",
        "identity": {
            "department_id": format!("eng {token}"),
            "user_id": "carol@example.com",
            "host_id": "build-host-7",
            "agent_id": format!("agent-{token}"),
            "agent_version": "password=Zx9kLm2Qw7",
            "model": "claude-sonnet-4"
        },
        "started_at": "2026-12-13T10:00:00Z",
        "ended_at": "2026-12-13T10:00:06Z",
        "status": "ok",
        "spans": [{
            "id": "s1",
            "parent_id": null,
            "name": format!("tool.fetch {token}"),
            "kind": "tool",
            "started_at": "2026-12-13T10:00:00Z",
            "ended_at": "2026-12-13T10:00:01Z",
            "status": "error",
            "input": { "path": "/Users/you/project/.env" },
            "output": "read /home/user/.ssh/config",
            "attributes": { "enduser.id": "dave@example.com", "app.detail": format!("token {token}") },
            "error": { "message": format!("failed with {token} at /Users/you/x"), "code": "E1", "http_status": 500 }
        }],
        "final_output": "done in /Users/you/project",
        "mission_override": "deploy to C:\\Users\\you\\app",
        "attributes": { "cwd": "/Users/you/project" }
    }))
    .expect("run parses");

    let scrubbed = redactor.scrub(run);
    let wire = serde_json::to_string(&scrubbed).unwrap();
    assert!(!wire.contains("a1B2c3D4e5F6g7H8"), "{wire}");
    assert!(!wire.contains("dave@example.com"), "{wire}");
    assert!(!wire.contains("Zx9kLm2Qw7"), "{wire}");
    assert!(!wire.contains("/Users/you/") && !wire.contains("/home/user/"), "{wire}");
    assert!(!wire.contains("Users\\\\you"), "{wire}");

    // An email used as a user id is who ran the agent, and the hub attributes runs by it.
    assert_eq!(scrubbed.identity.user_id, "carol@example.com");
    assert_eq!(scrubbed.identity.host_id, "build-host-7");
    assert_eq!(scrubbed.identity.model.as_deref(), Some("claude-sonnet-4"));
    assert_eq!(scrubbed.attributes["cwd"], "/Users/[REDACTED:USER]/project");
    assert_eq!(scrubbed.final_output, json!("done in /Users/[REDACTED:USER]/project"));
    assert_eq!(scrubbed.spans[0].output, Some(json!("read /home/[REDACTED:USER]/.ssh/config")));

    // A second pass, as the hub runs it, changes nothing.
    let again = redactor.rescrub(scrubbed.clone());
    assert_eq!(serde_json::to_value(&again.spans).unwrap(), serde_json::to_value(&scrubbed.spans).unwrap());
    assert_eq!(again.identity.user_id, scrubbed.identity.user_id);
}

#[test]
fn a_megabyte_of_ordinary_log_text_is_scrubbed_in_bounded_time() {
    let line = "2026-12-13T10:58:59Z INFO worker-7 export finished for account acct_e8gxd6ncf10epf status=200 bytes=605395\n";
    let text = line.repeat(1024 * 1024 / line.len() + 1);
    let started = std::time::Instant::now();
    let (out, summary) = Redactor::default_strict().scrub_str(&text);
    assert_eq!(summary.secrets_scrubbed, 0);
    assert_eq!(out, text);
    assert!(started.elapsed().as_secs() < 20, "took {:?}", started.elapsed());
}

#[test]
fn a_pasted_key_with_no_prefix_never_becomes_a_field_name_rule() {
    // Machine-made values in the shapes people paste: hex, base62, lower-case base32.
    let pasted = [
        "9f8a7c6b5d4e3f2a1b0c9d8e7f6a5b4c",
        "aB3dE5fG7hJ9kL1mN2pQ4rS6",
        "k3j9x2m4q8w7z5v6b1n0",
        "Zx9Qw3Er7Ty1Ui5Op2As",
        "qzxvkjwpmnbtrhgfdsclqzxv",
    ];
    for kind in ["auto", "field_name"] {
        for value in pasted {
            let error = derive_scrub_rule("Pasted", kind, value)
                .expect_err("a pasted key must not be saved as a field name");
            let message = error.to_string();
            assert!(!message.contains(value), "the refusal repeats the pasted value");

        }
    }

    // Names a person would choose are still accepted, digits and long words included.
    for name in [
        "db_password",
        "vaultPin",
        "sha256Fingerprint",
        "oauth2_token_v2",
        "x-internal-auth-token",
        "customerEncryptionPassphrase",
        "address_line_12",
        "strengthKey",
    ] {
        let rule = derive_scrub_rule("Named", "field_name", name).unwrap();
        assert_eq!(rule.kind, "field_name", "{name}");
        assert_eq!(rule.pattern, name);
    }
    for name in ["vaultPin", "sha256Fingerprint", "customerEncryptionPassphrase"] {
        let rule = derive_scrub_rule("Named", "auto", name).unwrap();
        assert_eq!(rule.kind, "field_name", "{name}");
    }
}

#[test]
fn a_password_written_as_user_password_at_host_in_an_identity_field_is_removed() {
    let redactor = Redactor::default_strict();
    let run_as = |user_id: &str| -> UnredactedRun {
        serde_json::from_value(json!({
            "id": "00000000-0000-4000-8000-000000000002",
            "identity": {
                "department_id": "eng",
                "user_id": user_id,
                "host_id": "build-host-7",
                "agent_id": "lead-finder"
            },
            "started_at": "2026-12-13T10:00:00Z",
            "ended_at": "2026-12-13T10:00:06Z",
            "status": "ok",
            "spans": [],
            "final_output": "done"
        }))
        .unwrap()
    };

    for (written, password, kept) in [
        ("svc:Tr0ub4dor&3xyz@db.internal", "Tr0ub4dor&3xyz", "svc:[REDACTED:URL_CREDENTIALS]@db.internal"),
        ("admin:hunter2@10.0.0.5:5432", "hunter2", "admin:[REDACTED:URL_CREDENTIALS]@10.0.0.5:5432"),
        ("deploy:Open!Sesame@prod-db.example.com", "Open!Sesame", "deploy:[REDACTED:URL_CREDENTIALS]@prod-db.example.com"),
    ] {
        let scrubbed = redactor.scrub(run_as(written));
        assert_eq!(scrubbed.identity.user_id, kept);
        assert!(!serde_json::to_string(&scrubbed).unwrap().contains(password));
        assert!(scrubbed.redaction_summary.secrets_scrubbed >= 1);
    }

    // Who someone is stays: a plain email address, and one written with its sign-in provider.
    for who in ["carol@example.com", "okta:carol.jones@example.com"] {
        let scrubbed = redactor.scrub(run_as(who));
        assert_eq!(scrubbed.identity.user_id, who);
        assert_eq!(scrubbed.redaction_summary.secrets_scrubbed, 0);
    }
}
