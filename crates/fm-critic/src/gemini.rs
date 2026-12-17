use std::time::Duration;

use async_trait::async_trait;
use fm_core::{CriticVerdict, MissionContract, RedactedRun, Tier1Result};
use serde_json::json;

use crate::{build_adversarial_prompt, parse_critic_verdict_json, CriticError, CriticProvider};

const DEFAULT_GEMINI_BASE_URL: &str = "https://generativelanguage.googleapis.com/v1beta";
const DEFAULT_TIMEOUT_SECS: u64 = 60;

/// Tier-2 critic provider backed by Google Gemini (`generateContent` API).
///
/// Authenticates via the `x-goog-api-key` HTTP header (never query-string credentials)
/// and supports VPC-local Vertex / private gateway endpoints via [`Self::with_vpc_endpoint`]
/// or [`Self::with_base_url`].
#[derive(Clone)]
pub struct GeminiProvider {
    api_key: String,
    model: String,
    base_url: String,
    vpc_local: bool,
    client: reqwest::Client,
}

impl std::fmt::Debug for GeminiProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GeminiProvider")
            .field("api_key", &"[REDACTED]")
            .field("model", &self.model)
            .field("base_url", &self.base_url)
            .field("vpc_local", &self.vpc_local)
            .finish()
    }
}

impl GeminiProvider {
    /// Create a provider targeting the public Gemini API (`vpc_local = false`).
    pub fn new(api_key: impl Into<String>, model: impl Into<String>) -> Self {
        Self::with_base_url(DEFAULT_GEMINI_BASE_URL, api_key, model, false)
    }

    /// Create a provider with a custom base URL (e.g., private gateway or test server)
    /// and explicit VPC-locality declaration.
    pub fn with_base_url(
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
            api_key: api_key.into(),
            model: model.into(),
            base_url: base_url.into(),
            vpc_local,
            client,
        }
    }

    /// Configure this provider to use a private VPC / Vertex AI endpoint and mark it VPC-local.
    pub fn with_vpc_endpoint(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = base_url.into();
        self.vpc_local = true;
        self
    }

    /// Override the underlying HTTP client.
    pub fn with_client(mut self, client: reqwest::Client) -> Self {
        self.client = client;
        self
    }

    pub fn model(&self) -> &str {
        &self.model
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }
}

#[async_trait]
impl CriticProvider for GeminiProvider {
    fn name(&self) -> &str {
        "gemini"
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
                "Gemini API key must not be empty".to_string(),
            ));
        }
        if self.model.trim().is_empty() {
            return Err(CriticError::Config(
                "Gemini model must not be empty".to_string(),
            ));
        }
        if self.base_url.trim().is_empty() {
            return Err(CriticError::Config(
                "Gemini base_url must not be empty".to_string(),
            ));
        }

        let prompt = build_adversarial_prompt(run, contract, tier1);
        let url = format!(
            "{}/models/{}:generateContent",
            self.base_url.trim_end_matches('/'),
            self.model
        );

        let payload = json!({
            "contents": [
                {
                    "role": "user",
                    "parts": [
                        { "text": prompt }
                    ]
                }
            ],
            "generationConfig": {
                "responseMimeType": "application/json",
                "temperature": 0.1
            }
        });

        let response = self
            .client
            .post(&url)
            .header("x-goog-api-key", &self.api_key)
            .json(&payload)
            .send()
            .await
            .map_err(|e| CriticError::Http(format!("Gemini request failed: {e}")))?;

        let status = response.status();
        let body_text = response
            .text()
            .await
            .map_err(|e| CriticError::Http(format!("failed reading Gemini response body: {e}")))?;

        if !status.is_success() {
            return Err(CriticError::Provider(format!(
                "Gemini API returned HTTP {}: {}",
                status.as_u16(),
                body_text
            )));
        }

        let body_json: serde_json::Value = serde_json::from_str(&body_text)
            .map_err(|e| CriticError::Parse(format!("invalid Gemini envelope JSON: {e}")))?;

        let text = body_json
            .pointer("/candidates/0/content/parts/0/text")
            .and_then(|v| v.as_str())
            .ok_or_else(|| {
                if let Some(err_msg) = body_json.pointer("/error/message").and_then(|v| v.as_str())
                {
                    CriticError::Provider(format!("Gemini API error: {err_msg}"))
                } else {
                    CriticError::Parse(
                        "Gemini response missing candidates[0].content.parts[0].text".to_string(),
                    )
                }
            })?;

        parse_critic_verdict_json(text, self.name())
    }
}
