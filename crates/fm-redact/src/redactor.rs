//! Core [`Redactor`] engine implementing the compile-time security boundary
//! (`UnredactedRun -> Redactor::scrub -> RedactedRun`) and Hub defense-in-depth `rescrub`.

use std::collections::HashSet;
use std::sync::{Arc, RwLock};

use fm_core::{RedactedRun, RedactionSummary, RunIdentity, ScrubRule, Span, SpanError, UnredactedRun};
use regex::Regex;
use serde_json::{Map, Value};

static IDENTITY_USERINFO_RE: once_cell::sync::Lazy<Regex> = once_cell::sync::Lazy::new(|| {
    Regex::new(r"^([^\s:@/]+):([^\s@]+)@([A-Za-z0-9.-]+(?::\d+)?(?:/\S*)?)$").unwrap()
});

use crate::bip39::{is_seed_label, redact_bip39_phrases, word_list_is_seed_phrase, PLACEHOLDER_SEED_PHRASE};
use crate::config::{RedactError, RedactorConfig};
use crate::detectors::{
    is_exact_bare_hex64, is_exact_evm_hex64, is_fully_redacted_placeholder, is_public_hash_key,
    is_solana_key_field, is_solana_keypair_array, normalize_field_name, record_hit,
    redact_solana_byte_array_in_str, replace_all_counted, CompiledJsonPathRule, CAT_CREDIT_CARD,
    CAT_EVM_PRIVKEY, CAT_JSON_PATH, CAT_RPC_KEY, CAT_SEED_PHRASE, CAT_SENSITIVE_FIELD,
    CAT_SOLANA_PRIVKEY, CAT_SSN, PLACEHOLDER_CREDIT_CARD, PLACEHOLDER_EVM_PRIVKEY,
    PLACEHOLDER_RPC_KEY, PLACEHOLDER_SENSITIVE_FIELD, PLACEHOLDER_SOLANA_PRIVKEY, PLACEHOLDER_SSN,
    SOLANA_BASE58_TOKEN_RE, SOLANA_CONTEXT_BASE58_RE,
};
use crate::encoded::{
    json_object_end, opens_json_object, restore_blobs, scrub_encoded_runs, scrub_percent_runs, Blobs,
    CAT_ENCODED_SECRET,
};
use crate::names::{
    classify_name, is_non_secret_value, is_pii_field_name, name_segments, value_is_secret_for,
    NameClass, WeakKind,
};
use crate::pii::{
    is_card_number, mask_home_paths, scrub_pii, CAT_ADDRESS, CAT_PHONE, PLACEHOLDER_ADDRESS,
    PLACEHOLDER_PHONE,
};
use crate::rules::{
    scan, scrub_auth_headers, scrub_key_blocks, scrub_named_values, scrub_tokens, scrub_urls,
    scrub_wallet_keys, Step,
};

/// How many layers of JSON-in-a-string, base64 or percent-encoding are opened.
const MAX_NESTING: u8 = 8;
/// A string longer than this is scrubbed as text, not parsed as one JSON document.
const MAX_JSON_TEXT_BYTES: usize = 2 * 1024 * 1024;
/// Stop looking for JSON objects inside a text after this many candidates fail to parse.
const MAX_JSON_MISSES: usize = 64;

/// What the surrounding JSON says about a string value.
#[derive(Clone, Copy, Default)]
struct TextContext {
    /// The value sits under a public hash field, so an exact `0x` + 64 hex value is kept.
    public_hash: bool,
    /// The value sits under a field that names a Solana key.
    solana_key: bool,
}

#[derive(Debug, Clone, Default)]
struct AdminOverlay {
    fields: HashSet<String>,
    regexes: Vec<CompiledCustomRegex>,
}

#[derive(Debug, Clone)]
struct CompiledCustomRegex {
    name: String,
    regex: Regex,
    placeholder: String,
}

/// High-speed secret & PII scrubbing engine enforcing the `UnredactedRun -> RedactedRun` boundary.
#[derive(Debug, Clone)]
pub struct Redactor {
    config: RedactorConfig,
    custom_regexes: Vec<CompiledCustomRegex>,
    json_path_rules: Vec<CompiledJsonPathRule>,
    sensitive_fields: HashSet<String>,
    /// Company rules taught from the Security page. Shared across clones of this redactor.
    admin: Arc<RwLock<Arc<AdminOverlay>>>,
}

impl Default for Redactor {
    fn default() -> Self {
        Self::default_strict()
    }
}

impl Redactor {
    /// Construct a `Redactor` from the provided [`RedactorConfig`], compiling all custom
    /// regex and JSON path rules up front.
    pub fn new(config: RedactorConfig) -> Result<Self, RedactError> {
        let mut custom_regexes = Vec::with_capacity(config.custom_regex_rules.len());
        for rule in &config.custom_regex_rules {
            let regex = Regex::new(&rule.pattern).map_err(|source| RedactError::InvalidRegex {
                name: rule.name.clone(),
                source,
            })?;
            custom_regexes.push(CompiledCustomRegex {
                name: rule.name.clone(),
                regex,
                placeholder: rule.placeholder.clone(),
            });
        }

        let mut json_path_rules = Vec::with_capacity(config.custom_json_path_rules.len());
        for rule in &config.custom_json_path_rules {
            json_path_rules.push(CompiledJsonPathRule::compile(rule)?);
        }

        let sensitive_fields: HashSet<String> = config
            .sensitive_field_names
            .iter()
            .map(|name| normalize_field_name(name))
            .filter(|name| !name.is_empty())
            .collect();

        Ok(Self {
            config,
            custom_regexes,
            json_path_rules,
            sensitive_fields,
            admin: Arc::new(RwLock::new(Arc::new(AdminOverlay::default()))),
        })
    }

    /// Replaces company scrub rules. Invalid regexes are skipped so one bad row cannot
    /// drop the rest or refuse startup. Field-name rules are matched by normalized key.
    pub fn apply_admin_rules(&self, rules: &[ScrubRule]) {
        let mut fields = HashSet::new();
        let mut regexes = Vec::new();
        for rule in rules {
            if rule.kind == "field_name" {
                let norm = normalize_field_name(&rule.pattern);
                if !norm.is_empty() {
                    fields.insert(norm);
                }
                continue;
            }
            if let Ok(regex) = Regex::new(&rule.pattern) {
                regexes.push(CompiledCustomRegex {
                    name: rule.label.clone(),
                    regex,
                    placeholder: rule.placeholder.clone(),
                });
            }
        }
        let mut guard = self
            .admin
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard = Arc::new(AdminOverlay { fields, regexes });
    }

    fn admin_overlay(&self) -> Arc<AdminOverlay> {
        self.admin
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// Construct a strict default `Redactor` with all built-in detectors enabled
    /// and stage `"ingress"`.
    pub fn default_strict() -> Self {
        Self::new(RedactorConfig::default()).expect("default RedactorConfig is always valid")
    }

    /// Construct a strict default `Redactor` tagged with a specific pipeline stage
    /// (e.g., `"local_ingress"` or `"hub_ingress"`).
    pub fn with_stage(stage: impl Into<String>) -> Self {
        let config = RedactorConfig {
            stage: stage.into(),
            ..RedactorConfig::default()
        };
        Self::new(config).expect("default RedactorConfig with stage is always valid")
    }

    /// Returns the configuration backing this `Redactor`.
    pub fn config(&self) -> &RedactorConfig {
        &self.config
    }

    /// Returns the stage name recorded by this `Redactor`.
    pub fn stage(&self) -> &str {
        &self.config.stage
    }

    /// Scrub an [`UnredactedRun`] across every user/agent-controlled field and produce
    /// a compile-time-verified [`RedactedRun`] via [`RedactedRun::from_scrubbed`].
    ///
    /// The identity fields (user, agent, host, department, version, model) go through the same
    /// pass as everything else, with one exception: a value that is only who someone is (an
    /// email address or a phone number used as a user id) is kept, because the hub attributes
    /// runs by it. A credential in an identity field is still scrubbed.
    pub fn scrub(&self, mut run: UnredactedRun) -> RedactedRun {
        let mut summary = self.new_summary();

        let mut spans = std::mem::take(&mut run.spans);
        let mut final_output = std::mem::take(&mut run.final_output);
        let mut attributes = std::mem::take(&mut run.attributes);
        let mission_override = run.mission_override.take();

        // Images and other binary data go first. No rule below can read or clean them.
        let binary = crate::binary::strip_run_parts(&mut spans, &mut final_output, &mut attributes);
        summary.binary_not_stored = binary.replaced;
        summary.binary_bytes_not_stored = binary.bytes;

        self.scrub_identity(&mut run.identity, &mut summary);
        let scrubbed_spans = self.scrub_spans(spans, &mut summary);
        let scrubbed_output = self.scrub_json_value(&final_output, &mut Vec::new(), &mut summary, 0, false);
        let scrubbed_attrs = self.scrub_json_map(&attributes, &mut Vec::new(), &mut summary, 0);
        let scrubbed_mission =
            mission_override.map(|mission| self.scrub_text(&mission, TextContext::default(), &mut summary, 0));

        RedactedRun::from_scrubbed(
            run,
            scrubbed_spans,
            scrubbed_output,
            scrubbed_attrs,
            scrubbed_mission,
            summary,
        )
    }

    /// Perform an additional defense-in-depth scrubbing pass on an already-`RedactedRun`
    /// (for example at central Hub ingress with additional org-wide rules), merging the
    /// new redaction summary via [`RedactedRun::from_rescrubbed`].
    pub fn rescrub(&self, mut run: RedactedRun) -> RedactedRun {
        let mut additional_summary = self.new_summary();

        let mut spans = std::mem::take(&mut run.spans);
        let mut final_output = std::mem::take(&mut run.final_output);
        let mut attributes = std::mem::take(&mut run.attributes);
        let mission_override = run.mission_override.take();

        // A run from a sender that still stores binary data loses it here.
        let binary = crate::binary::strip_run_parts(&mut spans, &mut final_output, &mut attributes);
        additional_summary.binary_not_stored = binary.replaced;
        additional_summary.binary_bytes_not_stored = binary.bytes;

        self.scrub_identity(&mut run.identity, &mut additional_summary);
        let scrubbed_spans = self.scrub_spans(spans, &mut additional_summary);
        let scrubbed_output =
            self.scrub_json_value(&final_output, &mut Vec::new(), &mut additional_summary, 0, false);
        let scrubbed_attrs =
            self.scrub_json_map(&attributes, &mut Vec::new(), &mut additional_summary, 0);
        let scrubbed_mission = mission_override
            .map(|mission| self.scrub_text(&mission, TextContext::default(), &mut additional_summary, 0));

        RedactedRun::from_rescrubbed(
            run,
            scrubbed_spans,
            scrubbed_output,
            scrubbed_attrs,
            scrubbed_mission,
            additional_summary,
        )
    }

    fn scrub_identity(&self, identity: &mut RunIdentity, summary: &mut RedactionSummary) {
        for field in [
            &mut identity.department_id,
            &mut identity.user_id,
            &mut identity.host_id,
            &mut identity.agent_id,
        ] {
            self.scrub_identity_field(field, summary);
        }
        for field in [&mut identity.agent_version, &mut identity.model] {
            if let Some(value) = field.as_mut() {
                self.scrub_identity_field(value, summary);
            }
        }
    }

    /// Scrubs one identity value, such as an agent name or a department, exactly as the
    /// identity of a run is scrubbed on the way in. A contract saved under the result meets
    /// the runs stored under the same name.
    pub fn scrub_identity_value(&self, value: &str) -> String {
        let mut field = value.to_string();
        self.scrub_identity_field(&mut field, &mut self.new_summary());
        field
    }

    fn scrub_identity_field(&self, field: &mut String, summary: &mut RedactionSummary) {
        // `user:password@host` with no scheme in front reads to the general pass as a
        // name and an email address, so it is handled here, where the whole field is
        // known to be one value.
        if let Some(caps) = IDENTITY_USERINFO_RE.captures(field) {
            let password = caps.get(2).map_or("", |m| m.as_str());
            let is_a_password = password
                .chars()
                .any(|c| c.is_ascii_digit() || !(c.is_alphabetic() || "._-+".contains(c)));
            if is_a_password {
                *field = format!(
                    "{}:{}@{}",
                    &caps[1],
                    crate::detectors::PLACEHOLDER_URL_CREDENTIALS,
                    &caps[3]
                );
                crate::detectors::record_hit(summary, crate::detectors::CAT_URL_CREDENTIALS, 1);
                return;
            }
        }
        let mut found = self.new_summary();
        let scrubbed = self.scrub_text(field, TextContext::default(), &mut found, 0);
        let only_who_someone_is = found
            .categories
            .iter()
            .all(|category| category == crate::detectors::CAT_EMAIL || category == CAT_PHONE);
        if found.secrets_scrubbed == 0 || only_who_someone_is {
            return;
        }
        *field = scrubbed;
        found.stages.clear();
        summary.merge(found);
    }

    /// Scrub a [`serde_json::Value`] recursively, applying JSON path rules, structural
    /// detectors, string detectors, and sensitive JSON field-name rules.
    pub fn scrub_json(&self, value: &Value) -> (Value, RedactionSummary) {
        let mut summary = self.new_summary();
        let scrubbed = self.scrub_json_value(value, &mut Vec::new(), &mut summary, 0, false);
        (scrubbed, summary)
    }

    /// Scrub a free-form string using all enabled built-in and custom regex detectors.
    pub fn scrub_str(&self, input: &str) -> (String, RedactionSummary) {
        let mut summary = self.new_summary();
        let scrubbed = self.scrub_text(input, TextContext::default(), &mut summary, 0);
        (scrubbed, summary)
    }

    fn new_summary(&self) -> RedactionSummary {
        let stages = if self.config.stage.is_empty() {
            Vec::new()
        } else {
            vec![self.config.stage.clone()]
        };
        RedactionSummary {
            secrets_scrubbed: 0,
            categories: Vec::new(),
            stages,
            binary_not_stored: 0,
            binary_bytes_not_stored: 0,
        }
    }

    fn scrub_spans(&self, spans: Vec<Span>, summary: &mut RedactionSummary) -> Vec<Span> {
        let ctx = TextContext::default();
        spans
            .into_iter()
            .map(|mut span| {
                span.name = self.scrub_text(&span.name, ctx, summary, 0);
                span.input = span
                    .input
                    .as_ref()
                    .map(|val| self.scrub_json_value(val, &mut Vec::new(), summary, 0, false));
                span.output = span
                    .output
                    .as_ref()
                    .map(|val| self.scrub_json_value(val, &mut Vec::new(), summary, 0, false));
                span.attributes = self.scrub_json_map(&span.attributes, &mut Vec::new(), summary, 0);
                span.error = span.error.map(|err| SpanError {
                    message: self.scrub_text(&err.message, ctx, summary, 0),
                    code: err.code.map(|c| self.scrub_text(&c, ctx, summary, 0)),
                    http_status: err.http_status,
                });
                span
            })
            .collect()
    }

    /// Scrubs one string. A string that is a whole JSON document is scrubbed as JSON, so field
    /// names count; anything else goes through the text rules.
    fn scrub_text(
        &self,
        input: &str,
        ctx: TextContext,
        summary: &mut RedactionSummary,
        depth: u8,
    ) -> String {
        if input.len() < 6 {
            return self.apply_custom_rules(input.to_string(), summary);
        }
        let trimmed = input.trim();
        let looks_like_json = trimmed.len() <= MAX_JSON_TEXT_BYTES
            && ((trimmed.starts_with('{') && trimmed.ends_with('}'))
                || (trimmed.starts_with('[') && trimmed.ends_with(']')));
        if depth < MAX_NESTING && looks_like_json {
            if let Ok(parsed) = serde_json::from_str::<Value>(trimmed) {
                if parsed.is_object() || parsed.is_array() {
                    let scrubbed =
                        self.scrub_json_value(&parsed, &mut Vec::new(), summary, depth + 1, false);
                    if scrubbed == parsed {
                        return input.to_string();
                    }
                    if let Ok(text) = serde_json::to_string(&scrubbed) {
                        return text;
                    }
                }
            }
        }
        self.scrub_plain(input, ctx, summary, depth)
    }

    fn scrub_plain(
        &self,
        input: &str,
        ctx: TextContext,
        summary: &mut RedactionSummary,
        depth: u8,
    ) -> String {
        let cfg = &self.config;
        let (digits, longest_run) = probe(input);
        let mut text = input.to_string();

        // 1. Private key blocks, so their base64 lines are not matched piecemeal later.
        if cfg.detect_pem_keys {
            text = scrub_key_blocks(text, summary);
        }

        // 2. JSON objects in the middle of a line, so field names count there too.
        if depth < MAX_NESTING && text.contains('{') {
            text = self.scrub_embedded_json(text, summary, depth);
        }

        // 3. URLs: `user:password@`, RPC keys, webhook addresses, token query parameters.
        if cfg.detect_rpc_urls {
            text = scrub_urls(text, summary, CAT_RPC_KEY, PLACEHOLDER_RPC_KEY, longest_run);
        }

        // 4. Tokens with a known shape, then Authorization and Cookie headers.
        if cfg.detect_api_keys {
            text = scrub_tokens(text, summary, longest_run);
            text = scrub_auth_headers(text, summary);
        }

        // 5. One layer of percent-encoding, base64 or hex. Long base64 that is not text is set aside.
        let mut blobs = Blobs::default();
        if cfg.detect_api_keys && depth < MAX_NESTING {
            text = scrub_percent_runs(text, &mut |decoded| {
                let mut inner = self.new_summary();
                let out = self.scrub_text(decoded, TextContext::default(), &mut inner, depth + 1);
                if inner.secrets_scrubbed == 0 {
                    return None;
                }
                for category in &inner.categories {
                    record_hit(summary, category, 1);
                }
                Some(out)
            });
            if longest_run >= 20 {
                let (next, hits) = scrub_encoded_runs(text, &mut blobs, &mut |decoded| {
                    let mut inner = self.new_summary();
                    self.scrub_text(decoded, TextContext::default(), &mut inner, depth + 1);
                    inner.secrets_scrubbed > 0
                });
                text = next;
                record_hit(summary, CAT_ENCODED_SECRET, hits);
            }
        }

        // 6. Wallet keys: labelled hex, `0x` + 64 hex outside a hash context, xprv, WIF, Solana.
        text = scrub_wallet_keys(
            text,
            summary,
            cfg.detect_evm_keys,
            ctx.public_hash,
            cfg.detect_btc_wif_keys,
            longest_run,
        );
        if cfg.detect_solana_keys {
            if text.contains('[') && text.contains(',') {
                let (next, hits) = redact_solana_byte_array_in_str(&text);
                if hits > 0 {
                    record_hit(summary, CAT_SOLANA_PRIVKEY, hits);
                    text = next;
                }
            }
            if longest_run >= 87 {
                if ctx.solana_key {
                    let (next, hits) =
                        replace_all_counted(&text, &SOLANA_BASE58_TOKEN_RE, PLACEHOLDER_SOLANA_PRIVKEY);
                    if hits > 0 {
                        record_hit(summary, CAT_SOLANA_PRIVKEY, hits);
                        text = next;
                    }
                }
                let (next, hits) = scan(text, &SOLANA_CONTEXT_BASE58_RE, |_, caps| {
                    Step::Replace(format!("{}{PLACEHOLDER_SOLANA_PRIVKEY}", &caps[1]))
                });
                text = next;
                record_hit(summary, CAT_SOLANA_PRIVKEY, hits);
            }
        }

        // 7. BIP-39 seed phrases.
        if cfg.detect_seed_phrases && text.len() >= 47 {
            let (next, hits) = redact_bip39_phrases(&text);
            if hits > 0 {
                record_hit(summary, CAT_SEED_PHRASE, hits);
                text = next;
            }
        }

        // 8. `name = value`, flags, headers and markup where the name says the value is a secret.
        if cfg.detect_sensitive_fields {
            text = scrub_named_values(text, summary);
        }

        // 9. Personal data, then the account name in home-folder paths.
        if cfg.detect_pii {
            text = scrub_pii(text, summary, digits);
            text = mask_home_paths(text);
        }

        // 10. Put back what was set aside, then custom rules and company rules.
        text = restore_blobs(text, &blobs);
        self.apply_custom_rules(text, summary)
    }

    fn apply_custom_rules(&self, mut text: String, summary: &mut RedactionSummary) -> String {
        for rule in &self.custom_regexes {
            let (next, hits) = replace_all_counted(&text, &rule.regex, &rule.placeholder);
            if hits > 0 {
                record_hit(summary, &rule.name, hits);
                text = next;
            }
        }
        let overlay = self.admin_overlay();
        for rule in &overlay.regexes {
            let (next, hits) = replace_all_counted(&text, &rule.regex, &rule.placeholder);
            if hits > 0 {
                record_hit(summary, &rule.name, hits);
                text = next;
            }
        }
        text
    }

    fn scrub_embedded_json(&self, text: String, summary: &mut RedactionSummary, depth: u8) -> String {
        let mut out: Option<String> = None;
        let mut last = 0usize;
        let mut i = 0usize;
        let mut misses = 0usize;
        while misses < MAX_JSON_MISSES {
            let Some(offset) = text[i..].find('{') else {
                break;
            };
            let start = i + offset;
            i = start + 1;
            if !opens_json_object(text.as_bytes(), start) {
                continue;
            }
            let Some(end) = json_object_end(text.as_bytes(), start) else {
                misses += 1;
                continue;
            };
            let Ok(Value::Object(map)) = serde_json::from_str::<Value>(&text[start..end]) else {
                misses += 1;
                continue;
            };
            let scrubbed = self.scrub_json_map(&map, &mut Vec::new(), summary, depth + 1);
            if scrubbed != map {
                if let Ok(rendered) = serde_json::to_string(&Value::Object(scrubbed)) {
                    let buf = out.get_or_insert_with(|| String::with_capacity(text.len()));
                    buf.push_str(&text[last..start]);
                    buf.push_str(&rendered);
                    last = end;
                }
            }
            i = end;
        }
        match out {
            Some(mut buf) => {
                buf.push_str(&text[last..]);
                buf
            }
            None => text,
        }
    }

    fn scrub_json_value(
        &self,
        value: &Value,
        path: &mut Vec<String>,
        summary: &mut RedactionSummary,
        depth: u8,
        public_hash: bool,
    ) -> Value {
        match value {
            Value::Null | Value::Bool(_) | Value::Number(_) => value.clone(),
            Value::String(s) => {
                let ctx = TextContext {
                    public_hash: public_hash && is_exact_evm_hex64(s.trim()),
                    solana_key: false,
                };
                Value::String(self.scrub_text(s, ctx, summary, depth))
            }
            Value::Array(arr) => {
                if self.config.detect_solana_keys && is_solana_keypair_array(arr) {
                    record_hit(summary, CAT_SOLANA_PRIVKEY, 1);
                    return Value::String(PLACEHOLDER_SOLANA_PRIVKEY.to_string());
                }
                if self.is_seed_word_list(arr.iter(), false) {
                    record_hit(summary, CAT_SEED_PHRASE, 1);
                    return Value::String(PLACEHOLDER_SEED_PHRASE.to_string());
                }
                let mut scrubbed_items = Vec::with_capacity(arr.len());
                for (idx, item) in arr.iter().enumerate() {
                    path.push(idx.to_string());
                    let scrubbed_item = if let Some(placeholder) = self.match_json_path_rule(path, item) {
                        record_hit(summary, CAT_JSON_PATH, 1);
                        Value::String(placeholder.to_string())
                    } else {
                        self.scrub_json_value(item, path, summary, depth, public_hash)
                    };
                    path.pop();
                    scrubbed_items.push(scrubbed_item);
                }
                Value::Array(scrubbed_items)
            }
            Value::Object(map) => Value::Object(self.scrub_json_map(map, path, summary, depth)),
        }
    }

    /// Returns `true` when every value is one BIP-39 word and together they are a seed phrase.
    fn is_seed_word_list<'a>(&self, values: impl Iterator<Item = &'a Value>, labelled: bool) -> bool {
        if !self.config.detect_seed_phrases {
            return false;
        }
        let mut words: Vec<String> = Vec::new();
        for value in values {
            match value.as_str() {
                Some(word) if word.len() <= 8 => words.push(word.to_string()),
                _ => return false,
            }
        }
        word_list_is_seed_phrase(&words, labelled)
    }

    fn scrub_json_map(
        &self,
        map: &Map<String, Value>,
        path: &mut Vec<String>,
        summary: &mut RedactionSummary,
        depth: u8,
    ) -> Map<String, Value> {
        let mut out = Map::with_capacity(map.len());
        let detect_names = self.config.detect_sensitive_fields;
        let json_rpc = map.contains_key("jsonrpc");
        let pair = if detect_names { name_value_pair(map) } else { None };

        for (key, val) in map {
            path.push(key.clone());

            // 1. Custom JSON path rules first so explicit path placeholders take precedence.
            if let Some(placeholder) = self.match_json_path_rule_with_key(path, key, val) {
                record_hit(summary, CAT_JSON_PATH, 1);
                out.insert(key.clone(), Value::String(placeholder.to_string()));
                path.pop();
                continue;
            }

            // 2. A field name can itself hold an email address or a token.
            let out_key = if key.len() >= 20 || key.contains('@') {
                self.scrub_text(key, TextContext::default(), summary, depth)
            } else {
                key.clone()
            };

            let mut class = if detect_names { self.class_for_key(key) } else { NameClass::None };
            if let Some((value_key, pair_class)) = pair {
                if key == value_key {
                    class = pair_class;
                }
            }
            let public_hash = is_public_hash_key(key) || (json_rpc && key == "result");

            let scrubbed_val = match val {
                Value::String(s) => {
                    let ctx = TextContext {
                        public_hash: public_hash && is_exact_evm_hex64(s.trim()),
                        solana_key: is_solana_key_field(key),
                    };
                    let mut scrubbed = self.scrub_text(s, ctx, summary, depth);

                    // 3. The field name decides after the content rules, so a specific
                    //    placeholder such as `[REDACTED:SEED_PHRASE]` wins.
                    if !scrubbed.trim().is_empty() && !scrubbed.contains("[REDACTED:") {
                        if let Some((placeholder, category)) = self.field_placeholder(key, class, &scrubbed) {
                            scrubbed = placeholder.to_string();
                            record_hit(summary, category, 1);
                        }
                    }
                    Value::String(scrubbed)
                }
                Value::Array(arr) => {
                    if self.config.detect_solana_keys && is_solana_keypair_array(arr) {
                        record_hit(summary, CAT_SOLANA_PRIVKEY, 1);
                        Value::String(PLACEHOLDER_SOLANA_PRIVKEY.to_string())
                    } else if self.is_seed_word_list(arr.iter(), is_seed_label(key)) {
                        record_hit(summary, CAT_SEED_PHRASE, 1);
                        Value::String(PLACEHOLDER_SEED_PHRASE.to_string())
                    } else if class == NameClass::Strong && !arr.is_empty() {
                        record_hit(summary, CAT_SENSITIVE_FIELD, 1);
                        Value::String(PLACEHOLDER_SENSITIVE_FIELD.to_string())
                    } else {
                        self.scrub_json_value(val, path, summary, depth, public_hash)
                    }
                }
                Value::Number(number) => match self.number_placeholder(key, class, &number.to_string()) {
                    Some((placeholder, category)) => {
                        record_hit(summary, category, 1);
                        Value::String(placeholder.to_string())
                    }
                    None => val.clone(),
                },
                Value::Object(inner) => {
                    if self.is_numbered_seed_object(inner, is_seed_label(key)) {
                        record_hit(summary, CAT_SEED_PHRASE, 1);
                        Value::String(PLACEHOLDER_SEED_PHRASE.to_string())
                    } else {
                        Value::Object(self.scrub_json_map(inner, path, summary, depth))
                    }
                }
                Value::Null | Value::Bool(_) => val.clone(),
            };

            out.insert(out_key, scrubbed_val);
            path.pop();
        }

        out
    }

    /// `{"1": "word", "2": "word", ...}`: a seed phrase written as a numbered object.
    fn is_numbered_seed_object(&self, map: &Map<String, Value>, labelled: bool) -> bool {
        if map.len() < 12 {
            return false;
        }
        let mut numbered: Vec<(u32, &Value)> = Vec::with_capacity(map.len());
        for (key, value) in map {
            match key.parse::<u32>() {
                Ok(index) => numbered.push((index, value)),
                Err(_) => return false,
            }
        }
        numbered.sort_by_key(|(index, _)| *index);
        self.is_seed_word_list(numbered.into_iter().map(|(_, value)| value), labelled)
    }

    /// Decides whether a string under `key` is replaced because of the field's name.
    fn field_placeholder(
        &self,
        key: &str,
        class: NameClass,
        value: &str,
    ) -> Option<(&'static str, &'static str)> {
        let secret = match class {
            NameClass::None => false,
            NameClass::Strong => !is_non_secret_value(value),
            other => value_is_secret_for(other, value),
        };
        if secret {
            if self.config.detect_evm_keys && is_exact_bare_hex64(value.trim()) {
                return Some((PLACEHOLDER_EVM_PRIVKEY, CAT_EVM_PRIVKEY));
            }
            return Some((PLACEHOLDER_SENSITIVE_FIELD, CAT_SENSITIVE_FIELD));
        }
        if !self.config.detect_pii {
            return None;
        }
        let segments = name_segments(key);
        let last = segments.last()?.as_str();
        let joined: String = segments.concat();
        let digits: Vec<u8> = value.bytes().filter(u8::is_ascii_digit).map(|b| b - b'0').collect();
        let number_like = value.chars().all(|c| c.is_ascii_digit() || " .-()+".contains(c));
        let has_alpha = value.bytes().any(|b| b.is_ascii_alphabetic());
        if (last == "ssn" || joined.ends_with("socialsecuritynumber")) && digits.len() == 9 && number_like {
            return Some((PLACEHOLDER_SSN, CAT_SSN));
        }
        if (PHONE_FIELDS.contains(&last) || joined.ends_with("phonenumber"))
            && number_like
            && (7..=15).contains(&digits.len())
        {
            return Some((PLACEHOLDER_PHONE, CAT_PHONE));
        }
        if is_pii_field_name(key) {
            if is_card_number(&digits) {
                return Some((PLACEHOLDER_CREDIT_CARD, CAT_CREDIT_CARD));
            }
            if (last == "cvv" || last == "cvc") && number_like && (3..=4).contains(&digits.len()) {
                return Some((PLACEHOLDER_SENSITIVE_FIELD, CAT_SENSITIVE_FIELD));
            }
        }
        let street_field = STREET_FIELDS.contains(&joined.as_str()) || STREET_FIELDS.contains(&last);
        if street_field && !digits.is_empty() && has_alpha && value.contains(' ') {
            return Some((PLACEHOLDER_ADDRESS, CAT_ADDRESS));
        }
        if (ADDRESS_FIELDS.contains(&last) || joined.ends_with("address")) && starts_like_street(value) {
            return Some((PLACEHOLDER_ADDRESS, CAT_ADDRESS));
        }
        None
    }

    /// Decides whether a number under `key` is replaced because of the field's name.
    fn number_placeholder(
        &self,
        key: &str,
        class: NameClass,
        number: &str,
    ) -> Option<(&'static str, &'static str)> {
        let whole = number.bytes().all(|b| b.is_ascii_digit());
        match class {
            NameClass::Strong => return Some((PLACEHOLDER_SENSITIVE_FIELD, CAT_SENSITIVE_FIELD)),
            NameClass::Weak(WeakKind::Digits) if whole && (4..=12).contains(&number.len()) => {
                return Some((PLACEHOLDER_SENSITIVE_FIELD, CAT_SENSITIVE_FIELD));
            }
            _ => {}
        }
        if !self.config.detect_pii || !whole {
            return None;
        }
        let segments = name_segments(key);
        let last = segments.last()?.as_str();
        let joined: String = segments.concat();
        let digits: Vec<u8> = number.bytes().map(|b| b - b'0').collect();
        if (last == "ssn" || joined.ends_with("socialsecuritynumber")) && (8..=9).contains(&digits.len()) {
            return Some((PLACEHOLDER_SSN, CAT_SSN));
        }
        if is_pii_field_name(key) && is_card_number(&digits) {
            return Some((PLACEHOLDER_CREDIT_CARD, CAT_CREDIT_CARD));
        }
        if (PHONE_FIELDS.contains(&last) || joined.ends_with("phonenumber")) && (7..=15).contains(&digits.len()) {
            return Some((PLACEHOLDER_PHONE, CAT_PHONE));
        }
        None
    }

    fn match_json_path_rule<'a>(&'a self, path: &[String], val: &Value) -> Option<&'a str> {
        if self.json_path_rules.is_empty() || !should_apply_json_path_rule(val) {
            return None;
        }
        let path_refs: Vec<&str> = path.iter().map(String::as_str).collect();
        for rule in &self.json_path_rules {
            if rule.matches(&path_refs) {
                if is_already_redacted_for_rule(val, &rule.placeholder) {
                    return None;
                }
                return Some(&rule.placeholder);
            }
        }
        None
    }

    fn match_json_path_rule_with_key<'a>(
        &'a self,
        path: &[String],
        key: &str,
        val: &Value,
    ) -> Option<&'a str> {
        if self.json_path_rules.is_empty() || !should_apply_json_path_rule(val) {
            return None;
        }
        if let Some(hit) = self.match_json_path_rule(path, val) {
            return Some(hit);
        }
        // Also support flat dotted OTel attribute keys like `"headers.authorization"`.
        if key.contains('.') {
            let mut expanded: Vec<&str> = Vec::with_capacity(path.len() + 4);
            for seg in &path[..path.len().saturating_sub(1)] {
                expanded.push(seg.as_str());
            }
            for part in key.split('.').filter(|p| !p.is_empty()) {
                expanded.push(part);
            }
            for rule in &self.json_path_rules {
                if rule.matches(&expanded) {
                    if is_already_redacted_for_rule(val, &rule.placeholder) {
                        return None;
                    }
                    return Some(&rule.placeholder);
                }
            }
        }
        None
    }

    /// Classifies a field name. Names listed in the configuration or taught from the Security
    /// page always count as secrets.
    fn class_for_key(&self, key: &str) -> NameClass {
        let overlay = self.admin_overlay();
        let in_set = |name: &str| {
            let norm = normalize_field_name(name);
            self.sensitive_fields.contains(&norm) || overlay.fields.contains(&norm)
        };
        if in_set(key) || key.rsplit_once('.').is_some_and(|(_, last)| in_set(last)) {
            return NameClass::Strong;
        }
        classify_name(key)
    }
}

const PHONE_FIELDS: &[&str] = &["phone", "mobile", "cell", "tel", "telephone", "fax", "msisdn"];
const STREET_FIELDS: &[&str] = &[
    "street", "streetaddress", "addressline1", "addressline2", "address1", "address2", "line1",
];
const ADDRESS_FIELDS: &[&str] = &["address", "addr"];
const PAIR_NAME_KEYS: &[&str] = &["name", "key", "field", "header", "Name", "Key", "parameter", "param", "variable"];
const PAIR_VALUE_KEYS: &[&str] = &["value", "Value", "val", "content"];

/// `{"name": "password", "value": "..."}`: the name sits in one field and the secret in another.
fn name_value_pair(map: &Map<String, Value>) -> Option<(&'static str, NameClass)> {
    if map.len() > 8 {
        return None;
    }
    let value_key = PAIR_VALUE_KEYS.iter().find(|k| map.get(**k).is_some_and(Value::is_string))?;
    for name_key in PAIR_NAME_KEYS {
        if let Some(name) = map.get(*name_key).and_then(Value::as_str) {
            let class = classify_name(name);
            if class != NameClass::None {
                return Some((value_key, class));
            }
        }
    }
    None
}

/// `742 Evergreen Terrace`: a house number, a space, then a word.
fn starts_like_street(value: &str) -> bool {
    let bytes = value.as_bytes();
    let digits = bytes.iter().take_while(|b| b.is_ascii_digit()).count();
    (1..=6).contains(&digits)
        && bytes.len() > digits + 3
        && bytes[digits] == b' '
        && bytes[digits + 1].is_ascii_alphabetic()
        && bytes[digits + 2].is_ascii_alphabetic()
}

/// One pass over the text: how many digits it holds, and how long its longest unbroken run of
/// token characters is. Rules that need a long token or a long number are skipped when there is none.
fn probe(input: &str) -> (usize, usize) {
    let mut digits = 0usize;
    let mut longest = 0usize;
    let mut current = 0usize;
    for b in input.bytes() {
        if b.is_ascii_digit() {
            digits += 1;
        }
        if b.is_ascii_alphanumeric() || matches!(b, b'_' | b'+' | b'/' | b'=' | b'.' | b'~' | b'-' | b':' | b'|') {
            current += 1;
            if current > longest {
                longest = current;
            }
        } else {
            current = 0;
        }
    }
    (digits, longest)
}

fn should_apply_json_path_rule(val: &Value) -> bool {
    match val {
        Value::Null => false,
        Value::String(s) => !s.trim().is_empty(),
        _ => true,
    }
}

fn is_already_redacted_for_rule(val: &Value, placeholder: &str) -> bool {
    match val {
        Value::String(s) => s == placeholder || is_fully_redacted_placeholder(s),
        _ => false,
    }
}
