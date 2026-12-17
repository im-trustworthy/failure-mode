use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::{ConnectInfo, FromRequestParts};
use axum::http::header::AUTHORIZATION;
use axum::http::request::Parts;
use fm_core::RoleScope;
use fm_store::hash_api_key;

use crate::error::ApiError;
use crate::state::AppState;

/// In-memory sliding-window limiter for failed authentication attempts.
///
/// It throttles callers that keep sending missing or invalid keys. A request that carries a
/// valid key is never rejected by it, so one misbehaving client cannot lock out everyone else.
#[derive(Clone, Debug)]
pub struct AuthRateLimiter {
    max_failures: usize,
    window: Duration,
    buckets: Arc<Mutex<HashMap<String, VecDeque<Instant>>>>,
}

impl Default for AuthRateLimiter {
    fn default() -> Self {
        Self::new(20, Duration::from_secs(60))
    }
}

impl AuthRateLimiter {
    pub fn new(max_failures: usize, window: Duration) -> Self {
        Self {
            max_failures: max_failures.max(1),
            window,
            buckets: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Returns `true` if the caller key has exceeded the allowed failed-auth rate.
    pub fn is_limited(&self, bucket_key: &str) -> bool {
        let now = Instant::now();
        let Ok(mut guard) = self.buckets.lock() else {
            return false;
        };
        let Some(entries) = guard.get_mut(bucket_key) else {
            return false;
        };
        while entries
            .front()
            .is_some_and(|ts| now.duration_since(*ts) > self.window)
        {
            entries.pop_front();
        }
        entries.len() >= self.max_failures
    }

    /// Records a failed authentication attempt under `bucket_key`.
    pub fn record_failure(&self, bucket_key: &str) {
        let now = Instant::now();
        if let Ok(mut guard) = self.buckets.lock() {
            // Bound total tracked buckets to prevent memory exhaustion under spoofed headers.
            if guard.len() >= 4096 && !guard.contains_key(bucket_key) {
                guard.clear();
            }
            let entries = guard.entry(bucket_key.to_string()).or_default();
            while entries
                .front()
                .is_some_and(|ts| now.duration_since(*ts) > self.window)
            {
                entries.pop_front();
            }
            entries.push_back(now);
        }
    }
}

/// Picks the bucket that failed attempts are counted under.
///
/// The bucket is the address of the connecting peer. `X-Forwarded-For` is only believed when
/// that peer is a loopback or private address, which is what a reverse proxy in front of the
/// hub looks like; the last entry is used because that is the one the nearest proxy appended.
/// A caller on the public internet therefore cannot pick its own bucket.
fn rate_limit_bucket(parts: &Parts) -> String {
    let peer = parts
        .extensions
        .get::<ConnectInfo<SocketAddr>>()
        .map(|info| info.0.ip());

    let Some(peer_ip) = peer else {
        return "direct".to_string();
    };

    if is_proxy_like(peer_ip) {
        let forwarded = parts
            .headers
            .get("x-forwarded-for")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.rsplit(',').next())
            .map(str::trim)
            .and_then(|s| s.parse::<IpAddr>().ok());
        if let Some(client_ip) = forwarded {
            return client_ip.to_string();
        }
    }

    peer_ip.to_string()
}

fn is_proxy_like(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback() || v4.is_private() || v4.is_link_local(),
        IpAddr::V6(v6) => {
            v6.is_loopback()
                || v6
                    .to_ipv4_mapped()
                    .is_some_and(|v4| v4.is_loopback() || v4.is_private() || v4.is_link_local())
                || (v6.segments()[0] & 0xfe00) == 0xfc00
        }
    }
}

/// Resolved authentication & multi-tenant authorization context for an HTTP request.
#[derive(Debug, Clone)]
pub struct AuthContext {
    pub actor: String,
    pub department_scope: Option<String>,
    pub scopes: Vec<RoleScope>,
    pub authenticated: bool,
}

impl AuthContext {
    /// Returns true if any held scope satisfies `required`.
    pub fn has_scope(&self, required: RoleScope) -> bool {
        self.scopes.iter().any(|s| s.satisfies(required))
    }

    /// Ensures the caller holds a scope satisfying `required`, returning `403 Forbidden` otherwise.
    pub fn require_scope(&self, required: RoleScope) -> Result<(), ApiError> {
        if self.has_scope(required) {
            Ok(())
        } else {
            Err(ApiError::Forbidden(format!(
                "missing required scope '{required}'"
            )))
        }
    }

    /// Ensures the caller is not limited to one department. Hub-wide configuration (alert
    /// destinations, integration credentials, company scrub rules) affects every department, so
    /// a department-scoped key may read it but not change it.
    pub fn require_hub_wide(&self, what: &str) -> Result<(), ApiError> {
        match &self.department_scope {
            Some(scoped) => Err(ApiError::Forbidden(format!(
                "key is scoped to department '{scoped}' and cannot change {what}; use a key without a department scope"
            ))),
            None => Ok(()),
        }
    }

    /// Ensures a department-scoped key can only access resources in its own department.
    pub fn enforce_department(&self, target_dept: &str) -> Result<(), ApiError> {
        if let Some(scoped) = &self.department_scope {
            if scoped != target_dept {
                return Err(ApiError::Forbidden(format!(
                    "key is scoped to department '{scoped}', cannot access department '{target_dept}'"
                )));
            }
        }
        Ok(())
    }
}

impl FromRequestParts<AppState> for AuthContext {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let bucket = rate_limit_bucket(parts);
        let too_many = || {
            ApiError::TooManyRequests(
                "too many failed authentication attempts; retry later".to_string(),
            )
        };

        let raw_key = extract_api_key(parts)?;

        let Some(raw_key) = raw_key else {
            if !state.require_auth {
                return Ok(AuthContext {
                    actor: state.default_user.clone(),
                    department_scope: None,
                    scopes: vec![RoleScope::Admin],
                    authenticated: false,
                });
            }
            if state.auth_limiter.is_limited(&bucket) {
                return Err(too_many());
            }
            state.auth_limiter.record_failure(&bucket);
            return Err(ApiError::Unauthorized(
                "missing API key; supply 'Authorization: Bearer <key>' or 'x-api-key' header"
                    .to_string(),
            ));
        };

        let key_hash = hash_api_key(&raw_key);
        let record = match state.store.find_api_key_by_hash(&key_hash).await? {
            Some(rec) => rec,
            None => {
                if state.require_auth && state.auth_limiter.is_limited(&bucket) {
                    return Err(too_many());
                }
                state.auth_limiter.record_failure(&bucket);
                return Err(ApiError::Unauthorized(
                    "invalid or revoked API key".to_string(),
                ));
            }
        };

        Ok(AuthContext {
            actor: format!("key:{}", record.name),
            department_scope: record.department_id,
            scopes: record.scopes,
            authenticated: true,
        })
    }
}

fn extract_api_key(parts: &Parts) -> Result<Option<String>, ApiError> {
    if let Some(auth_val) = parts.headers.get(AUTHORIZATION) {
        let header_str = auth_val.to_str().map_err(|_| {
            ApiError::Unauthorized("Authorization header contains invalid UTF-8".to_string())
        })?;
        let trimmed = header_str.trim();
        if !trimmed.is_empty() {
            if let Some((scheme, token)) = trimmed.split_once(char::is_whitespace) {
                if scheme.eq_ignore_ascii_case("bearer") {
                    let token = token.trim();
                    if token.is_empty() {
                        return Err(ApiError::Unauthorized(
                            "empty Bearer token in Authorization header".to_string(),
                        ));
                    }
                    return Ok(Some(token.to_string()));
                }
            }
            return Err(ApiError::Unauthorized(
                "unsupported Authorization header; expected 'Bearer <api-key>'".to_string(),
            ));
        }
    }

    if let Some(api_key_val) = parts.headers.get("x-api-key") {
        let key_str = api_key_val.to_str().map_err(|_| {
            ApiError::Unauthorized("x-api-key header contains invalid UTF-8".to_string())
        })?;
        let trimmed = key_str.trim();
        if !trimmed.is_empty() {
            return Ok(Some(trimmed.to_string()));
        }
    }

    Ok(None)
}
