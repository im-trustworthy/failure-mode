use std::fmt;
use std::time::Duration;

use async_trait::async_trait;
use fm_core::{CriticVerdict, MissionContract, RedactedRun, Tier1Result};
use serde_json::{json, Value};

use crate::http::{error_for_status, is_retryable, mask_secret, retry_after, short_detail};
use crate::prompt::{critic_verdict_json_schema, CRITIC_SYSTEM_PROMPT};
use crate::{build_adversarial_prompt, parse_critic_verdict_json, CriticError, CriticProvider};

/// Public Claude API address. `--critic-url` replaces it for a gateway.
pub const DEFAULT_ANTHROPIC_BASE_URL: &str = "https://api.anthropic.com";
/// Model asked when `--critic-model` is not given.
pub const DEFAULT_ANTHROPIC_MODEL: &str = "claude-haiku-5-5";
/// API version sent in the `anthropic-version` header.
pub const ANTHROPIC_API_VERSION: &str = "2026-10-21";

/// Room for the model's thinking and its short JSON verdict.
const MAX_TOKENS: u32 = 16_000;
const DEFAULT_TIMEOUT_SECS: u64 = 120;
/// Attempts per run when the API is rate limited, overloaded or failing (first try included).
const MAX_ATTEMPTS: u32 = 3;
/// Longest wait between attempts, whatever `retry-after` asks for.
const MAX_RETRY_WAIT: Duration = Duration::from_secs(30);
const LABEL: &str = "Anthropic API";

/// Tier-2 critic provider calling the Claude Messages API (`POST /v1/messages`).
///
/// The answer is held to the verdict's JSON Schema with structured outputs
/// (`output_config.format`). No sampling parameters are sent: current models refuse them.
#[derive(Clone)]
pub struct AnthropicProvider {
    base_url: String,
    api_key: String,
    model: String,
    vpc_local: bool,
    retry_backoff: Duration,
    client: reqwest::Client,
}

impl fmt::Debug for AnthropicProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AnthropicProvider")
            .field("base_url", &self.base_url)
            .field("api_key", &"[REDACTED]")
            .field("model", &self.model)
            .field("vpc_local", &self.vpc_local)
            .finish()
    }
}

impl AnthropicProvider {
    /// Create a provider for `base_url` (`https://api.anthropic.com`, with or without `/v1`).
    pub fn new(
        base_url: impl Into<String>,
        api_key: impl Into<String>,
        model: impl Into<String>,
        vpc_local: bool,
    ) -> Self {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(DEFAULT_TIMEOUT_SECS))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            base_url: base_url.into(),
            api_key: api_key.into(),
            model: model.into(),
            vpc_local,
            retry_backoff: Duration::from_secs(2),
            client,
        }
    }

    /// Override the underlying HTTP client (for example a shorter timeout).
    pub fn with_client(mut self, client: reqwest::Client) -> Self {
        self.client = client;
        self
    }

    /// Wait before a retry when the API gives no `retry-after`. Doubles on each retry.
    pub fn with_retry_backoff(mut self, backoff: Duration) -> Self {
        self.retry_backoff = backoff;
        self
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    pub fn model(&self) -> &str {
        &self.model
    }

    fn messages_url(&self) -> String {
        let base = self.base_url.trim().trim_end_matches('/');
        if base.ends_with("/v1") {
            format!("{base}/messages")
        } else {
            format!("{base}/v1/messages")
        }
    }

    fn secret(&self) -> Option<&str> {
        Some(self.api_key.as_str())
    }

    fn request_body(&self, prompt: String) -> Value {
        json!({
            "model": self.model,
            "max_tokens": MAX_TOKENS,
            "system": CRITIC_SYSTEM_PROMPT,
            "messages": [{"role": "user", "content": prompt}],
            "output_config": {
                "format": {"type": "json_schema", "schema": critic_verdict_json_schema()}
            }
        })
    }

    /// Reads the verdict out of a successful Messages API answer.
    fn verdict_from_message(&self, body: &Value) -> Result<CriticVerdict, CriticError> {
        let stop_reason = body
            .get("stop_reason")
            .and_then(Value::as_str)
            .unwrap_or("");
        let text: String = body
            .get("content")
            .and_then(Value::as_array)
            .map(|blocks| {
                blocks
                    .iter()
                    .filter(|b| b.get("type").and_then(Value::as_str) == Some("text"))
                    .filter_map(|b| b.get("text").and_then(Value::as_str))
                    .collect::<Vec<_>>()
                    .join("")
            })
            .unwrap_or_default();
        match stop_reason {
            "refusal" => Err(CriticError::Refused(format!(
                "{LABEL}: the model declined to review this run (stop_reason refusal)"
            ))),
            "max_tokens" => Err(CriticError::Parse(format!(
                "{LABEL}: the answer was cut off at max_tokens ({MAX_TOKENS}) before the verdict was complete"
            ))),
            _ => parse_critic_verdict_json(&text, self.name()).map_err(|e| match e {
                CriticError::Parse(msg) => {
                    CriticError::Parse(mask_secret(&format!("{LABEL}: {msg}"), self.secret()))
                }
                other => other,
            }),
        }
    }
}

#[async_trait]
impl CriticProvider for AnthropicProvider {
    fn name(&self) -> &str {
        "anthropic"
    }

    fn model_name(&self) -> Option<&str> {
        Some(&self.model)
    }

    fn is_vpc_local(&self) -> bool {
        self.vpc_local
    }

    async fn evaluate(
        &self,
        run: &RedactedRun,
        contract: Option<&MissionContract>,
        tier1: &Tier1Result,
    ) -> Result<CriticVerdict, CriticError> {
        if self.api_key.trim().is_empty() {
            return Err(CriticError::Config(
                "the Anthropic critic needs an API key".to_string(),
            ));
        }
        if self.model.trim().is_empty() {
            return Err(CriticError::Config(
                "the Anthropic critic needs a model name".to_string(),
            ));
        }

        let url = self.messages_url();
        let body = self.request_body(build_adversarial_prompt(run, contract, tier1));
        let mut wait = self.retry_backoff;
        let mut attempt = 1;
        let started = std::time::Instant::now();
        loop {
            let response = self
                .client
                .post(&url)
                .header("x-api-key", self.api_key.trim())
                .header("anthropic-version", ANTHROPIC_API_VERSION)
                .json(&body)
                .send()
                .await
                .map_err(|e| {
                    let kind = if e.is_timeout() { "timed out" } else { "failed" };
                    CriticError::Http(mask_secret(
                        &format!("{LABEL} request {kind}: {e}"),
                        self.secret(),
                    ))
                })?;

            let status = response.status().as_u16();
            let asked_wait = retry_after(response.headers());
            let text = response.text().await.map_err(|e| {
                CriticError::Http(format!("failed reading the {LABEL} answer: {e}"))
            })?;

            if (200..300).contains(&status) {
                let parsed: Value = serde_json::from_str(&text).map_err(|e| {
                    CriticError::Parse(format!("{LABEL} answer is not JSON: {e}"))
                })?;
                // Token counts and time, so the cost of the critic can be checked in the log.
                let usage = |field: &str| {
                    parsed
                        .pointer(&format!("/usage/{field}"))
                        .and_then(Value::as_u64)
                        .unwrap_or(0)
                };
                let (input_tokens, output_tokens) = (usage("input_tokens"), usage("output_tokens"));
                let stop_reason = parsed.get("stop_reason").and_then(Value::as_str).unwrap_or("");
                tracing::info!(
                    model = %self.model,
                    input_tokens,
                    output_tokens,
                    stop_reason,
                    attempts = attempt,
                    elapsed_ms = started.elapsed().as_millis() as u64,
                    "Anthropic critic answered"
                );
                return self.verdict_from_message(&parsed);
            }

            let detail = short_detail(&text, self.secret());
            if is_retryable(status) && attempt < MAX_ATTEMPTS {
                let pause = asked_wait.unwrap_or(wait).min(MAX_RETRY_WAIT);
                tracing::info!(
                    status,
                    attempt,
                    wait_ms = pause.as_millis() as u64,
                    "Anthropic critic busy; retrying"
                );
                tokio::time::sleep(pause).await;
                wait = wait.saturating_mul(2);
                attempt += 1;
                continue;
            }

            let err = error_for_status(status, LABEL, &detail);
            return Err(match err {
                // Still busy after every retry.
                CriticError::Provider(msg) if is_retryable(status) => CriticError::Busy(format!(
                    "{msg} (after {MAX_ATTEMPTS} attempts)"
                )),
                CriticError::Busy(msg) => {
                    CriticError::Busy(format!("{msg} (after {MAX_ATTEMPTS} attempts)"))
                }
                other => other,
            });
        }
    }
}
