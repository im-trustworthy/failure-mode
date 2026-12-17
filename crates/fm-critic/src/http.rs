//! Small helpers shared by the critic providers that call a model over HTTP.

use std::time::Duration;

use crate::CriticError;

/// Longest piece of a provider's error body kept in an error message.
const MAX_DETAIL_CHARS: usize = 300;

/// Turns a failed HTTP answer into the error that says what kind of failure it was.
pub(crate) fn error_for_status(status: u16, label: &str, detail: &str) -> CriticError {
    let text = format!("{label} returned HTTP {status}: {detail}");
    match status {
        401 | 403 => CriticError::Auth(text),
        400 | 404 | 413 | 422 => CriticError::Rejected(text),
        429 | 529 => CriticError::Busy(text),
        500..=599 => CriticError::Provider(text),
        _ => CriticError::Provider(text),
    }
}

/// Whether an answer with this status is worth sending again after a wait.
pub(crate) fn is_retryable(status: u16) -> bool {
    matches!(status, 429 | 500 | 502 | 503 | 504 | 529)
}

/// The provider's own error message when the body is JSON, otherwise the start of the body.
/// Any copy of `secret` is masked, so a key echoed back by a gateway never reaches a log.
pub(crate) fn short_detail(body: &str, secret: Option<&str>) -> String {
    let parsed: Option<serde_json::Value> = serde_json::from_str(body).ok();
    let message = parsed
        .as_ref()
        .and_then(|v| {
            v.pointer("/error/message")
                .or_else(|| v.pointer("/message"))
                .and_then(|m| m.as_str())
                .map(str::to_string)
        })
        .unwrap_or_else(|| body.trim().to_string());
    let mut out: String = message.chars().take(MAX_DETAIL_CHARS).collect();
    if message.chars().count() > MAX_DETAIL_CHARS {
        out.push_str("...");
    }
    mask_secret(&out, secret)
}

/// Replaces every copy of `secret` in `text`.
pub(crate) fn mask_secret(text: &str, secret: Option<&str>) -> String {
    match secret.map(str::trim).filter(|s| s.len() >= 4) {
        Some(s) => text.replace(s, "[REDACTED]"),
        None => text.to_string(),
    }
}

/// The wait a `retry-after` header asks for, in whole seconds.
pub(crate) fn retry_after(headers: &reqwest::header::HeaderMap) -> Option<Duration> {
    headers
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<f64>().ok())
        .filter(|s| s.is_finite() && *s >= 0.0)
        .map(Duration::from_secs_f64)
}
