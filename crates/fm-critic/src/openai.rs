use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use fm_core::{CriticVerdict, MissionContract, RedactedRun, Tier1Result};
use serde_json::json;

use crate::http::{error_for_status, mask_secret, short_detail};
use crate::prompt::CRITIC_SYSTEM_PROMPT;
use crate::{build_adversarial_prompt, parse_critic_verdict_json, CriticError, CriticProvider};

const DEFAULT_TIMEOUT_SECS: u64 = 60;

/// Tier-2 critic provider targeting any OpenAI-compatible `/chat/completions` endpoint
/// (e.g., OpenAI, vLLM, Ollama, LiteLLM, Azure OpenAI, or private VPC gateways).
///
/// It asks for `response_format: json_object` and a low `temperature`. An endpoint that
/// answers HTTP 400 naming one of those fields gets the request again without it, once, and
/// the field stays off for the rest of the process. Anthropic models are not served through
/// this provider: use [`crate::AnthropicProvider`].
#[derive(Clone)]
pub struct OpenAiCompatibleProvider {
    base_url: String,
    api_key: Option<String>,
    model: String,
    vpc_local: bool,
    client: reqwest::Client,
    skip_response_format: Arc<AtomicBool>,
    skip_temperature: Arc<AtomicBool>,
}

impl fmt::Debug for OpenAiCompatibleProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OpenAiCompatibleProvider")
            .field("base_url", &self.base_url)
            .field("api_key", &self.api_key.as_ref().map(|_| "[REDACTED]"))
            .field("model", &self.model)
            .field("vpc_local", &self.vpc_local)
            .finish()
    }
}

impl OpenAiCompatibleProvider {
    /// Create a new OpenAI-compatible critic provider.
    pub fn new(
        base_url: impl Into<String>,
        api_key: Option<String>,
        model: impl Into<String>,
        vpc_local: bool,
    ) -> Self {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(DEFAULT_TIMEOUT_SECS))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());

        Self {
            base_url: base_url.into(),
            api_key,
            model: model.into(),
            vpc_local,
            client,
            skip_response_format: Arc::new(AtomicBool::new(false)),
            skip_temperature: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Override the underlying HTTP client.
    pub fn with_client(mut self, client: reqwest::Client) -> Self {
        self.client = client;
        self
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    pub fn model(&self) -> &str {
        &self.model
    }
}

#[async_trait]
impl CriticProvider for OpenAiCompatibleProvider {
    fn name(&self) -> &str {
        "openai_compatible"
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
        if self.base_url.trim().is_empty() {
            return Err(CriticError::Config(
                "OpenAI-compatible base_url must not be empty".to_string(),
            ));
        }
        if self.model.trim().is_empty() {
            return Err(CriticError::Config(
                "OpenAI-compatible model must not be empty".to_string(),
            ));
        }

        let prompt = build_adversarial_prompt(run, contract, tier1);
        let url = format!("{}/chat/completions", self.base_url.trim_end_matches('/'));
        let secret = self.api_key.as_deref();

        // At most one extra attempt per optional field the endpoint refuses.
        let mut attempts_left = 3;
        let body_text = loop {
            attempts_left -= 1;
            let mut payload = json!({
                "model": self.model,
                "messages": [
                    {"role": "system", "content": CRITIC_SYSTEM_PROMPT},
                    {"role": "user", "content": prompt}
                ]
            });
            if !self.skip_temperature.load(Ordering::Relaxed) {
                payload["temperature"] = json!(0.1);
            }
            if !self.skip_response_format.load(Ordering::Relaxed) {
                payload["response_format"] = json!({ "type": "json_object" });
            }

            let mut request = self.client.post(&url).json(&payload);
            if let Some(key) = secret.map(str::trim).filter(|k| !k.is_empty()) {
                request = request.bearer_auth(key);
            }

            let response = request.send().await.map_err(|e| {
                CriticError::Http(mask_secret(
                    &format!("OpenAI-compatible request failed: {e}"),
                    secret,
                ))
            })?;
            let status = response.status();
            let body_text = response.text().await.map_err(|e| {
                CriticError::Http(format!(
                    "failed reading OpenAI-compatible response body: {e}"
                ))
            })?;
            if status.is_success() {
                break body_text;
            }

            let detail = short_detail(&body_text, secret);
            if status.as_u16() == 400 && attempts_left > 0 {
                let lower = body_text.to_ascii_lowercase();
                let field = if lower.contains("response_format")
                    && !self.skip_response_format.swap(true, Ordering::Relaxed)
                {
                    Some("response_format")
                } else if lower.contains("temperature")
                    && !self.skip_temperature.swap(true, Ordering::Relaxed)
                {
                    Some("temperature")
                } else {
                    None
                };
                if let Some(field) = field {
                    tracing::warn!(
                        field,
                        "OpenAI-compatible endpoint refused a request field; sending again without it from now on"
                    );
                    continue;
                }
            }
            return Err(error_for_status(
                status.as_u16(),
                "OpenAI-compatible API",
                &detail,
            ));
        };

        let body_json: serde_json::Value = serde_json::from_str(&body_text).map_err(|e| {
            CriticError::Parse(format!("invalid OpenAI-compatible envelope JSON: {e}"))
        })?;

        let content = body_json
            .pointer("/choices/0/message/content")
            .and_then(|v| v.as_str())
            .ok_or_else(|| {
                if let Some(err_msg) = body_json.pointer("/error/message").and_then(|v| v.as_str())
                {
                    CriticError::Provider(format!("OpenAI-compatible API error: {err_msg}"))
                } else {
                    CriticError::Parse(
                        "OpenAI-compatible response missing choices[0].message.content".to_string(),
                    )
                }
            })?;

        parse_critic_verdict_json(content, self.name())
    }
}
