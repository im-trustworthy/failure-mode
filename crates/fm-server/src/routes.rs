use std::collections::BTreeMap;

use axum::extract::{DefaultBodyLimit, Path, Query, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, patch, post};
use axum::{Json, Router};
use chrono::{DateTime, Utc};
use fm_core::{
    normalize_otlp_traces, AnalyzedRun, ApiKeyRecord, AuditEvent, ContractProposal,
    DeploymentMode, FeedbackKind, FleetSummary, IngestQueueStats, IntegrationSettings,
    IssueStatus, MissionContract, PublicIntegrationSettings, RedactionSummary, ReplayFixture,
    RoleScope, RunFeedback, RunFilter, RunSummary, Severity, SlackTemplateConfig, StorageStats,
    SuppressionRule, SyncBatch, SyncBundle, TrackedIssue, TriageClassification,
    TriageRecommendation, UnredactedRun, VerdictStatus,
};
use fm_detect::{build_replay_fixture, propose_contract_from_failure};
use fm_report::{
    apply_slack_template, compute_issue_fingerprint, render_cli_operator_caveat,
    render_engineering_markdown, render_incident_bundle_json, render_operator_markdown_with_rules,
    render_slack_engineering_payload, render_slack_operator_payload,
    render_slack_webhook_payload, IssueContext, ReportEngine,
};
use fm_store::{hash_api_key, StoreError};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tower_http::trace::TraceLayer;
use uuid::Uuid;

use crate::assets;
use crate::auth::AuthContext;
use crate::capture_pause::{get_capture, pause_capture_route, resume_capture_route};
use crate::inbox::{build_inbox, InboxEscalation, SimilarGroup};
use crate::webhook::{deliver_test_alert, NotificationOutcome, INLINE_ALERT_TIMEOUT};
use crate::scrub_admin::{
    create_scrub_rule, delete_scrub_rule, list_scrub_rules, preview_scrub_rule,
};
use crate::error::ApiError;
use crate::pipeline;
use crate::state::{AppState, ProblemKind, ProblemsSnapshot, ServerMode, SystemProblem};
use crate::sync::{flush_outbox_once, SyncFlushReport};
use crate::triage::{
    scrub_contract_text, validate_contract_not_loosened, A_PERSON_CAN_CHANGE_THIS,
};

const MAX_BODY_BYTES: usize = 16 * 1024 * 1024; // 16 MiB for OTLP / sync batches

/// The header a setup tool of the tool server sends with a change it makes, so the audit
/// log can name the tool. It grants nothing: the key on the request decides what is allowed.
pub const SETUP_TOOL_HEADER: &str = "x-failuremode-tool";

/// Sent with `PUT /v1/contracts/{agent_id}` by `save_contract`: what the contract looked like
/// when the person approved the change (see [`contract_state_hash`]). The save is refused
/// when the contract is no longer that.
pub const EXPECTED_CONTRACT_HEADER: &str = "x-failuremode-expected-contract";

/// Who the audit log names for a change a setup tool made on a server that takes requests
/// without a key.
pub const SETUP_TOOL_ACTOR: &str = "mcp:setup";

/// The setup tool named on the request, when it is one this server knows.
fn setup_tool(headers: &HeaderMap) -> Option<&'static str> {
    match headers.get(SETUP_TOOL_HEADER)?.to_str().ok()?.trim() {
        "save_contract" => Some("save_contract"),
        "prove_it_works" => Some("prove_it_works"),
        _ => None,
    }
}

/// The actor written to the audit log for a change a setup tool made. A request with a key
/// keeps the key's name. A request without one, on a personal companion, is named for the
/// tool server and not for the login name of the person at the computer.
fn setup_tool_actor(auth: &AuthContext) -> String {
    if auth.authenticated {
        auth.actor.clone()
    } else {
        SETUP_TOOL_ACTOR.to_string()
    }
}

/// A short fingerprint of a saved contract, or of there being none. Two calls agree exactly
/// when the contract has not changed in between.
pub fn contract_state_hash(contract: Option<&MissionContract>) -> String {
    use sha2::{Digest, Sha256};
    match contract {
        None => "none".to_string(),
        Some(contract) => {
            let bytes = serde_json::to_vec(contract).unwrap_or_default();
            hex::encode(Sha256::digest(&bytes))
        }
    }
}

/// Builds the complete Axum router with API endpoints, strict origin policy, tracing, and embedded SPA assets.
pub fn build_router(state: AppState) -> Router {
    Router::new()
        .route("/healthz", get(healthz))
        .route("/v1/session", get(session))
        .route("/metrics", get(prometheus_metrics))
        .route("/v1/runs", post(ingest_run).get(list_runs))
        .route("/v1/runs/{id}", get(get_run))
        .route("/v1/runs/{id}/report", get(get_run_report))
        .route("/v1/runs/{id}/replay-fixture", get(export_replay_fixture))
        .route("/v1/runs/{id}/contract-proposal", get(propose_contract))
        .route("/v1/runs/{id}/feedback", post(add_feedback))
        .route("/v1/traces", post(ingest_otlp_traces))
        .route("/v1/sync/batch", post(ingest_sync_batch))
        .route("/v1/sync/trigger", post(trigger_sync))
        .route("/v1/contracts", get(list_contracts))
        .route(
            "/v1/contracts/{agent_id}",
            get(get_contract).put(upsert_contract).delete(delete_contract),
        )
        .route(
            "/v1/sample-runs",
            post(add_sample_runs).get(count_sample_runs).delete(delete_sample_runs),
        )
        .route("/v1/fleet/summary", get(fleet_summary))
        .route("/v1/stats/daily", get(daily_stats))
        .route("/v1/capture", get(get_capture))
        .route("/v1/capture/pause", post(pause_capture_route))
        .route("/v1/capture/resume", post(resume_capture_route))
        .route("/v1/storage/stats", get(storage_stats))
        .route("/v1/issues", get(list_issues))
        .route("/v1/issues/{fingerprint}", patch(update_issue_status))
        .route(
            "/v1/issues/{fingerprint}/triage",
            get(get_issue_triage).post(post_issue_triage),
        )
        .route("/v1/issues/{fingerprint}/linear", post(create_linear_issue_route))
        .route("/v1/suppressions", get(list_suppressions))
        .route("/v1/suppressions/{id}", delete(delete_suppression))
        .route("/v1/settings", get(get_settings).put(update_settings))
        .route(
            "/v1/security/scrub-rules",
            get(list_scrub_rules).post(create_scrub_rule),
        )
        .route(
            "/v1/security/scrub-rules/preview",
            post(preview_scrub_rule),
        )
        .route("/v1/security/scrub-rules/{id}", delete(delete_scrub_rule))
        .route("/v1/settings/test-slack", post(test_slack_settings))
        .route("/v1/settings/test-alert", post(test_alert_settings))
        .route("/v1/system/problems", get(system_problems))
        .route("/v1/settings/test-linear", post(test_linear_settings))
        .route("/v1/webhooks/slack/actions", post(slack_interactive_actions))
        .route("/v1/audit", get(list_audit))
        .route("/v1/keys", post(create_key).get(list_keys))
        .route("/v1/keys/{id}", delete(revoke_key))
        .fallback(assets::serve_static_asset)
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .layer(TraceLayer::new_for_http())
        .layer(middleware::from_fn_with_state(
            state.clone(),
            enforce_origin_policy,
        ))
        .with_state(state)
}

/// Guards the API against requests a browser makes on behalf of another website.
///
/// Two checks run before any route:
///
/// 1. **Host** (only when the server accepts requests without a key): the `Host` header must be
///    a loopback name, an IP address, the configured dashboard host, or a name passed with
///    `--allowed-host`. A website that re-points its own DNS name at this machine (DNS
///    rebinding) still sends its own name in `Host`, so it is refused.
/// 2. **Origin**: a browser request must come from a loopback origin or the configured
///    dashboard URL. When keys are required, the server's own origin is also accepted, so the
///    embedded dashboard works on whatever host name the hub is reached by; a foreign page
///    still cannot act, because it does not hold a key.
///
/// Callers that are not browsers (SDK, CLI, curl, hub sync) send no `Origin` and pass check 2.
async fn enforce_origin_policy(
    State(state): State<AppState>,
    req: Request,
    next: Next,
) -> Response {
    let request_authority = req
        .headers()
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string)
        .or_else(|| req.uri().authority().map(|a| a.as_str().to_string()));

    let dashboard_url = state.webhook_config.dashboard_url.as_deref();

    if !state.require_auth {
        if let Some(authority) = request_authority.as_deref() {
            if !is_allowed_host(authority, dashboard_url, &state.allowed_hosts) {
                let host = split_authority(authority).0;
                return ApiError::Forbidden(format!(
                    "requests addressed to host '{host}' are refused while this server accepts requests without an API key; start it with `--allowed-host {host}` to permit that name"
                ))
                .into_response();
            }
        }
    }

    let origin_header = req
        .headers()
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let Some(origin) = origin_header else {
        return next.run(req).await;
    };

    let same_origin = state.require_auth
        && request_authority
            .as_deref()
            .is_some_and(|authority| origin_matches_authority(&origin, authority));

    if !same_origin && !is_allowed_origin(&origin, dashboard_url) {
        return ApiError::Forbidden(format!(
            "cross-origin browser request from '{origin}' is blocked by FailureMode origin policy; if this is the dashboard's own address, set `--dashboard-url` to it"
        ))
        .into_response();
    }

    if req.method() == Method::OPTIONS {
        let mut resp = StatusCode::NO_CONTENT.into_response();
        attach_cors_headers(resp.headers_mut(), &origin);
        return resp;
    }

    let mut resp = next.run(req).await;
    attach_cors_headers(resp.headers_mut(), &origin);
    resp
}

/// Splits `host[:port]` (with an optional bracketed IPv6 host) into a lowercase host and a port.
fn split_authority(authority: &str) -> (String, Option<u16>) {
    let trimmed = authority.trim();
    let trimmed = trimmed.rsplit('@').next().unwrap_or(trimmed);
    if let Some(rest) = trimmed.strip_prefix('[') {
        if let Some((host, tail)) = rest.split_once(']') {
            let port = tail.strip_prefix(':').and_then(|p| p.parse().ok());
            return (host.to_ascii_lowercase(), port);
        }
    }
    match trimmed.rsplit_once(':') {
        Some((host, port)) if !host.contains(':') => {
            (host.to_ascii_lowercase(), port.parse().ok())
        }
        _ => (trimmed.to_ascii_lowercase(), None),
    }
}

fn is_loopback_name(host: &str) -> bool {
    host == "localhost" || host.ends_with(".localhost")
}

/// Whether a `Host` header is acceptable on a server that takes requests without a key.
fn is_allowed_host(authority: &str, dashboard_url: Option<&str>, extra: &[String]) -> bool {
    let (host, _) = split_authority(authority);
    let host = host.trim_end_matches('.');
    if host.is_empty() || is_loopback_name(host) || host.parse::<std::net::IpAddr>().is_ok() {
        return true;
    }
    if extra
        .iter()
        .any(|allowed| allowed.trim().trim_end_matches('.').eq_ignore_ascii_case(host))
    {
        return true;
    }
    dashboard_url
        .and_then(|dash| reqwest::Url::parse(dash).ok())
        .and_then(|url| url.host_str().map(str::to_ascii_lowercase))
        .is_some_and(|dash_host| dash_host == host)
}

/// Whether a browser `Origin` names the same host and port the request was addressed to.
/// The scheme is not compared, because a TLS-terminating proxy hands the hub plain HTTP.
fn origin_matches_authority(origin: &str, authority: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(origin) else {
        return false;
    };
    if !matches!(parsed.scheme(), "http" | "https") {
        return false;
    }
    let Some(origin_host) = parsed.host_str() else {
        return false;
    };
    let origin_host = origin_host
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase();
    let (host, port) = split_authority(authority);
    if origin_host != host {
        return false;
    }
    match port {
        Some(port) => parsed.port_or_known_default() == Some(port),
        None => parsed.port().is_none(),
    }
}

fn is_allowed_origin(origin: &str, dashboard_url: Option<&str>) -> bool {
    let Ok(parsed) = reqwest::Url::parse(origin) else {
        return false;
    };

    // Permit same-machine loopback origins (embedded dashboard / Vite dev server).
    if matches!(parsed.scheme(), "http" | "https") {
        if let Some(host) = parsed.host_str() {
            let h = host.to_ascii_lowercase();
            if h == "127.0.0.1" || h == "localhost" || h == "[::1]" || h == "::1" {
                return true;
            }
        }
    }

    // Also allow the explicitly configured dashboard origin if present.
    if let Some(dash) = dashboard_url {
        if let Ok(dash_url) = reqwest::Url::parse(dash) {
            if parsed.scheme() == dash_url.scheme()
                && parsed.host_str() == dash_url.host_str()
                && parsed.port_or_known_default() == dash_url.port_or_known_default()
            {
                return true;
            }
        }
    }

    false
}

fn attach_cors_headers(headers: &mut axum::http::HeaderMap, origin: &str) {
    if let Ok(val) = HeaderValue::from_str(origin) {
        headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, val);
    }
    headers.insert(header::VARY, HeaderValue::from_static("Origin"));
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_METHODS,
        HeaderValue::from_static("GET, POST, PUT, PATCH, DELETE, OPTIONS"),
    );
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_HEADERS,
        HeaderValue::from_static("authorization, content-type, x-api-key"),
    );
}

#[derive(Debug, Serialize, Deserialize)]
pub struct HealthResponse {
    pub status: String,
    pub mode: ServerMode,
    pub version: String,
    pub sync_enabled: bool,
    pub critic_provider: String,
    /// The model the second review asks, when one is configured. Left out for the built-in
    /// rule check. Only the name: never the key or the address.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub critic_model: Option<String>,
    pub auth_required: bool,
    pub ingest_queue: IngestQueueStats,
    /// How many things FailureMode itself is failing to do right now.
    #[serde(default)]
    pub system_problem_count: usize,
    /// Those problems, oldest first. The technical `detail` is left out when the server
    /// requires an API key, because `/healthz` itself never asks for one.
    #[serde(default)]
    pub system_problems: Vec<SystemProblem>,
    /// Problems that were resolved in the last 24 hours.
    #[serde(default)]
    pub system_problems_recently_resolved: Vec<SystemProblem>,
    /// True while the companion is paused and records nothing. Always false on a hub.
    #[serde(default)]
    pub capture_paused: bool,
    /// When a timed pause ends. `null` when not paused, or paused until resumed.
    #[serde(default)]
    pub capture_paused_until: Option<DateTime<Utc>>,
    /// Runs that arrived during the current pause and were not recorded.
    #[serde(default)]
    pub capture_not_recorded_while_paused: u64,
    /// Whether an alert sent now would carry a link to the dashboard. A companion links to
    /// the address it serves on. A hub has a link only once a dashboard address is set.
    #[serde(default)]
    pub alerts_carry_a_link: bool,
    /// The process id of the program answering. `failuremode install` compares it before and
    /// after restarting the background service, to tell the service from a copy started by
    /// hand at the same address. Left out when the server requires an API key and none is given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    /// The dashboard of the team hub this companion sends its runs to: scheme, host and
    /// port only. The local dashboard links to it. Left out when there is no hub, on a hub
    /// itself, and when the server requires an API key and none is given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hub_address: Option<String>,
}

/// What the signed-in key is allowed to see. Derived from [`RoleScope::satisfies`],
/// so Admin includes engineering and operator, and Engineer includes operator.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccessFlags {
    pub operator: bool,
    pub engineering: bool,
    pub admin: bool,
    pub ingest: bool,
    pub sync: bool,
}

/// Identity of the caller. The dashboard uses this to choose a workspace and to
/// hide data the key is not allowed to see. No key material is returned.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionResponse {
    pub auth_required: bool,
    pub authenticated: bool,
    pub actor: String,
    pub department_id: Option<String>,
    pub scopes: Vec<RoleScope>,
    pub access: AccessFlags,
}

async fn session(State(state): State<AppState>, auth: AuthContext) -> Json<SessionResponse> {
    let access = AccessFlags {
        operator: auth.has_scope(RoleScope::Operator),
        engineering: auth.has_scope(RoleScope::Engineer),
        admin: auth.has_scope(RoleScope::Admin),
        ingest: auth.has_scope(RoleScope::Ingest),
        sync: auth.has_scope(RoleScope::Sync),
    };
    Json(SessionResponse {
        auth_required: state.require_auth,
        authenticated: auth.authenticated,
        actor: auth.actor,
        department_id: auth.department_scope,
        scopes: auth.scopes,
        access,
    })
}

/// True when the request carries an API key the server knows. Used where a route answers
/// everyone but says more to a caller with a key. A wrong key is not counted as a failed login.
async fn caller_has_known_key(state: &AppState, headers: &HeaderMap) -> bool {
    let bearer = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| {
            let (scheme, token) = value.trim().split_once(char::is_whitespace)?;
            scheme.eq_ignore_ascii_case("bearer").then(|| token.trim().to_string())
        });
    let key = bearer
        .or_else(|| {
            headers
                .get("x-api-key")
                .and_then(|value| value.to_str().ok())
                .map(|value| value.trim().to_string())
        })
        .filter(|key| !key.is_empty());
    let Some(key) = key else {
        return false;
    };
    matches!(state.store.find_api_key_by_hash(&hash_api_key(&key)).await, Ok(Some(_)))
}

async fn healthz(State(state): State<AppState>, headers: HeaderMap) -> Json<HealthResponse> {
    // A hub answers health checks from anyone (load balancers, uptime monitors), but only a
    // caller with a key learns the version, the critic, the queue and the problem list.
    if state.require_auth && !caller_has_known_key(&state, &headers).await {
        return Json(HealthResponse {
            status: "ok".to_string(),
            mode: state.mode,
            version: String::new(),
            sync_enabled: false,
            critic_provider: String::new(),
            critic_model: None,
            auth_required: true,
            ingest_queue: IngestQueueStats::default(),
            system_problem_count: 0,
            system_problems: Vec::new(),
            system_problems_recently_resolved: Vec::new(),
            capture_paused: false,
            capture_paused_until: None,
            capture_not_recorded_while_paused: 0,
            alerts_carry_a_link: false,
            pid: None,
            hub_address: None,
        });
    }
    let ingest_queue = state.ingest_queue.stats().await;
    let mut problems = state.problems().snapshot();
    if state.require_auth {
        strip_problem_details(&mut problems);
    }
    let capture = state.capture_pause.view(Utc::now());
    let alerts_carry_a_link = state.alerts_carry_a_link().await;
    // The model in effect: the second look saved in the dashboard, or the one given at start.
    let critic_in_effect = state
        .second_look()
        .await
        .map(|look| look.worker)
        .unwrap_or_else(|| state.critic.clone());
    Json(HealthResponse {
        status: "ok".to_string(),
        mode: state.mode,
        version: env!("CARGO_PKG_VERSION").to_string(),
        sync_enabled: state.sync_config.is_some(),
        critic_provider: critic_in_effect.primary().name().to_string(),
        critic_model: critic_in_effect
            .primary()
            .model_name()
            .map(str::trim)
            .filter(|model| !model.is_empty())
            .map(str::to_string),
        auth_required: state.require_auth,
        ingest_queue,
        system_problem_count: problems.active.len(),
        system_problems: problems.active,
        system_problems_recently_resolved: problems.recently_resolved,
        capture_paused: capture.paused,
        capture_paused_until: capture.until,
        capture_not_recorded_while_paused: capture.not_recorded_while_paused,
        alerts_carry_a_link,
        pid: Some(std::process::id()),
        hub_address: state
            .sync_config
            .as_ref()
            .and_then(|sync| crate::open::hub_dashboard_address(&sync.hub_url)),
    })
}

/// What a sender is told when its run arrived while capture was paused. The status code is
/// the one it would have got anyway, so nothing breaks and nothing is sent again.
const NOT_RECORDED_WHILE_PAUSED: &str =
    "Capture is paused, so this was not recorded. Run `failuremode resume` to record again.";

fn strip_problem_details(problems: &mut ProblemsSnapshot) {
    for problem in problems
        .active
        .iter_mut()
        .chain(problems.recently_resolved.iter_mut())
    {
        problem.detail.clear();
    }
}

/// Lists what FailureMode itself is failing to do, and what it recently recovered from.
///
/// Any dashboard key may read it, so the banner shows for everyone. The technical `detail`
/// is kept for engineer and admin keys, the same bar as the rest of the fleet API.
async fn system_problems(
    State(state): State<AppState>,
    auth: AuthContext,
) -> Result<Json<ProblemsSnapshot>, ApiError> {
    auth.require_scope(RoleScope::Operator)?;
    let mut problems = state.problems().snapshot();
    if !auth.has_scope(RoleScope::Engineer) {
        strip_problem_details(&mut problems);
    }
    Ok(Json(problems))
}

#[derive(Debug, Serialize, Deserialize)]
pub struct StorageStatsResponse {
    pub storage: StorageStats,
    pub ingest_queue: IngestQueueStats,
}

async fn storage_stats(
    State(state): State<AppState>,
    auth: AuthContext,
) -> Result<Json<StorageStatsResponse>, ApiError> {
    auth.require_scope(RoleScope::Engineer)?;
    // The figures cover the whole database (every department's runs, the audit log, the
    // outbox), so a key limited to one department may not read them.
    if let Some(scoped) = &auth.department_scope {
        return Err(ApiError::Forbidden(format!(
            "storage figures cover every department, and this key is limited to department '{scoped}'; use a key without a department"
        )));
    }
    let storage = state.store.storage_stats().await?;
    let ingest_queue = state.ingest_queue.stats().await;
    Ok(Json(StorageStatsResponse {
        storage,
        ingest_queue,
    }))
}

#[derive(Debug, Default, Deserialize)]
struct IngestQuery {
    #[serde(rename = "async", default)]
    async_mode: bool,
}

async fn ingest_run(
    State(state): State<AppState>,
    auth: AuthContext,
    Query(query): Query<IngestQuery>,
    Json(mut run): Json<UnredactedRun>,
) -> Result<Response, ApiError> {
    auth.require_scope(RoleScope::Ingest)?;
    pipeline::normalize_run_identity(&state, &mut run);
    auth.enforce_department(&run.identity.department_id)?;

    if state.capture_pause.turns_away(1) {
        let status = if query.async_mode {
            StatusCode::ACCEPTED
        } else {
            StatusCode::CREATED
        };
        return Ok((
            status,
            Json(json!({
                "recorded": false,
                "paused": true,
                "queued": false,
                "accepted": 0,
                "run_ids": [],
                "evicted_oldest": false,
                "message": NOT_RECORDED_WHILE_PAUSED,
            })),
        )
            .into_response());
    }

    if query.async_mode {
        let run_id = run.id;
        let evicted = state
            .ingest_queue
            .push_for(
                &state,
                crate::ingest_queue::QueuedRunItem {
                    actor: auth.actor.clone(),
                    source: "native",
                    run,
                },
            )
            .await;
        return Ok((
            StatusCode::ACCEPTED,
            Json(json!({
                "queued": true,
                "accepted": 1,
                "run_ids": [run_id],
                "evicted_oldest": evicted,
            })),
        )
            .into_response());
    }

    let analyzed = pipeline::analyze_and_store_detached(&state, run).await?;

    let details = json!({
        "agent_id": analyzed.run.identity.agent_id,
        "verdict_status": analyzed.report.status,
        "secrets_scrubbed": analyzed.run.redaction_summary.secrets_scrubbed,
        "failure_codes": analyzed.report.engineering.failure_codes,
    });
    state
        .audit_event(
            &auth.actor,
            Some(&analyzed.run.identity.department_id),
            "run.ingested",
            "run",
            &analyzed.run.id.to_string(),
            details,
        )
        .await?;

    Ok((StatusCode::CREATED, Json(analyzed)).into_response())
}

#[derive(Debug, Serialize, Deserialize)]
pub struct OtlpIngestResponse {
    pub accepted: usize,
    pub runs: Vec<AnalyzedRun>,
}

async fn ingest_otlp_traces(
    State(state): State<AppState>,
    auth: AuthContext,
    Query(query): Query<IngestQuery>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Result<Response, ApiError> {
    auth.require_scope(RoleScope::Ingest)?;

    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok());
    let content_encoding = headers
        .get(header::CONTENT_ENCODING)
        .and_then(|v| v.to_str().ok());
    let payload = fm_core::decode_otlp_payload(&body, content_type, content_encoding)?;

    let default_dept = auth
        .department_scope
        .as_deref()
        .unwrap_or(&state.default_department);
    let mut normalized_runs = normalize_otlp_traces(payload, Some(default_dept))?;

    // Enforce department isolation across every run in the batch before writing any state.
    for run in &mut normalized_runs {
        pipeline::normalize_run_identity(&state, run);
        auth.enforce_department(&run.identity.department_id)?;
    }

    if state.capture_pause.turns_away(normalized_runs.len()) {
        let queued_mode = query.async_mode || state.otlp_async;
        let status = if queued_mode {
            StatusCode::ACCEPTED
        } else {
            StatusCode::OK
        };
        return Ok((
            status,
            Json(json!({
                "recorded": false,
                "paused": true,
                "queued": false,
                "accepted": 0,
                "runs": [],
                "run_ids": [],
                "evicted_oldest": 0,
                "message": NOT_RECORDED_WHILE_PAUSED,
            })),
        )
            .into_response());
    }

    if query.async_mode || state.otlp_async {
        let mut run_ids = Vec::with_capacity(normalized_runs.len());
        let mut evicted_count = 0usize;
        for run in normalized_runs {
            run_ids.push(run.id);
            if state
                .ingest_queue
                .push_for(
                    &state,
                    crate::ingest_queue::QueuedRunItem {
                        actor: auth.actor.clone(),
                        source: "otlp",
                        run,
                    },
                )
                .await
            {
                evicted_count += 1;
            }
        }
        return Ok((
            StatusCode::ACCEPTED,
            Json(json!({
                "queued": true,
                "accepted": run_ids.len(),
                "run_ids": run_ids,
                "evicted_oldest": evicted_count,
            })),
        )
            .into_response());
    }

    let mut analyzed_runs = Vec::with_capacity(normalized_runs.len());
    for run in normalized_runs {
        let analyzed = pipeline::analyze_and_store_detached(&state, run).await?;
        state
            .audit_event(
                &auth.actor,
                Some(&analyzed.run.identity.department_id),
                "run.ingested",
                "run",
                &analyzed.run.id.to_string(),
                json!({
                    "source": "otlp",
                    "agent_id": analyzed.run.identity.agent_id,
                    "verdict_status": analyzed.report.status,
                    "secrets_scrubbed": analyzed.run.redaction_summary.secrets_scrubbed,
                    "failure_codes": analyzed.report.engineering.failure_codes,
                }),
            )
            .await?;
        analyzed_runs.push(analyzed);
    }

    Ok(Json(OtlpIngestResponse {
        accepted: analyzed_runs.len(),
        runs: analyzed_runs,
    })
    .into_response())
}

#[derive(Debug, Serialize, Deserialize)]
pub struct SyncBatchResponse {
    pub synced: usize,
    pub run_ids: Vec<Uuid>,
}

async fn ingest_sync_batch(
    State(state): State<AppState>,
    auth: AuthContext,
    Json(batch): Json<SyncBatch>,
) -> Result<Response, ApiError> {
    auth.require_scope(RoleScope::Sync)?;
    auth.enforce_department(&batch.department_id)?;

    // Validate department scope for every bundle prior to persisting anything.
    for bundle in &batch.bundles {
        auth.enforce_department(&bundle.analyzed.run.identity.department_id)?;
    }

    if state.capture_pause.turns_away(batch.bundles.len()) {
        return Ok(Json(json!({
            "recorded": false,
            "paused": true,
            "synced": 0,
            "run_ids": [],
            "message": NOT_RECORDED_WHILE_PAUSED,
        }))
        .into_response());
    }

    let mut run_ids = Vec::with_capacity(batch.bundles.len());

    for mut bundle in batch.bundles {
        // 1. Defense-in-depth Hub ingress rescrub across run AND every persisted report/finding/critic field.
        let mut rescrubbed = state.redactor.rescrub(bundle.analyzed.run);
        rescrubbed.identity.deployment_mode = DeploymentMode::HubSynced;

        let mut extra_redactions = RedactionSummary::default();
        scrub_synced_analysis(&state.redactor, &mut bundle.analyzed.tier1, &mut bundle.analyzed.critic, &mut bundle.analyzed.report, &mut extra_redactions);
        if extra_redactions.secrets_scrubbed > 0 {
            rescrubbed.redaction_summary.merge(extra_redactions);
        }

        // 2. Do not blindly trust sender verdicts: re-evaluate Tier-1 on the Hub against the
        //    re-scrubbed trace and Hub's department contract + baseline.
        let hub_contract = state
            .store
            .get_contract(
                &rescrubbed.identity.department_id,
                &rescrubbed.identity.agent_id,
            )
            .await?;
        let hub_baseline = state
            .store
            .get_baseline_samples(
                &rescrubbed.identity.department_id,
                &rescrubbed.identity.agent_id,
                30,
            )
            .await?;
        let hub_tier1 = state
            .detector
            .analyze(&rescrubbed, hub_contract.as_ref(), &hub_baseline);

        let sender_status = bundle.analyzed.report.status;
        let hub_tier1_status = hub_tier1.worst_status();
        let mut upgraded_verdict = false;

        if hub_tier1_status > sender_status || (!hub_tier1.findings.is_empty() && bundle.analyzed.tier1.findings.is_empty()) {
            // Merge any Hub-detected findings the sender omitted and regenerate an authoritative report.
            for finding in hub_tier1.findings {
                let duplicate = bundle
                    .analyzed
                    .tier1
                    .findings
                    .iter()
                    .any(|f| f.code == finding.code && f.span_ids == finding.span_ids);
                if !duplicate {
                    bundle.analyzed.tier1.findings.push(finding);
                }
            }
            if bundle.analyzed.tier1.baseline_snapshot.is_none() {
                bundle.analyzed.tier1.baseline_snapshot = hub_tier1.baseline_snapshot;
            }
            bundle.analyzed.tier1.should_escalate_to_critic |= hub_tier1.should_escalate_to_critic;

            bundle.analyzed.report = ReportEngine::generate(
                &rescrubbed,
                hub_contract.as_ref(),
                &bundle.analyzed.tier1,
                bundle.analyzed.critic.as_ref(),
            );
            upgraded_verdict = bundle.analyzed.report.status > sender_status;
        }

        // Nothing that arrives is a sample: the mark is never read from what was sent, and
        // a report that arrives saying it is about a sample loses those words.
        ReportEngine::unlabel_as_sample(&mut bundle.analyzed.report);

        bundle.analyzed.report.engineering.redaction_summary =
            rescrubbed.redaction_summary.clone();
        bundle.analyzed.report.engineering.identity = rescrubbed.identity.clone();
        bundle.analyzed.run = rescrubbed;

        let run_id = bundle.analyzed.run.id;
        // 3. Immutable within department; rejects cross-tenant ID reuse with 409 Conflict.
        let newly_inserted = state.store.save_synced_run(&bundle.analyzed).await?;

        if upgraded_verdict && newly_inserted {
            state
                .audit_event(
                    &auth.actor,
                    Some(&bundle.analyzed.run.identity.department_id),
                    "sync.verdict_upgraded",
                    "run",
                    &run_id.to_string(),
                    json!({
                        "sender_status": sender_status,
                        "hub_status": bundle.analyzed.report.status,
                        "agent_id": bundle.analyzed.run.identity.agent_id,
                    }),
                )
                .await?;
        }

        if newly_inserted && bundle.analyzed.report.status != VerdictStatus::Healthy {
            pipeline::record_issue_and_notify(&state, &bundle.analyzed).await;
        }

        if !bundle.feedback.is_empty() {
            let existing = state.store.list_feedback(run_id, None).await?;
            // One issue occurrence per escalated run, however many notes or re-syncs arrive.
            let mut escalation_recorded = existing
                .iter()
                .any(|e| e.kind == FeedbackKind::EscalateToEngineering);
            for mut fb in bundle.feedback {
                fb.run_id = run_id;
                fb.actor = state.redactor.scrub_str(&fb.actor).0;
                fb.note = fb.note.map(|n| state.redactor.scrub_str(&n).0);
                let already_exists = existing.iter().any(|e| {
                    e.kind == fb.kind
                        && e.note == fb.note
                        && e.actor == fb.actor
                        && e.created_at == fb.created_at
                });
                if !already_exists {
                    state.store.add_feedback(&fb, None).await?;
                    if fb.kind == FeedbackKind::EscalateToEngineering && !escalation_recorded {
                        escalation_recorded = true;
                        // Use the run as the Hub stored it, so the note lands under the same
                        // fingerprint the Inbox computes when it is read.
                        let stored = state.store.get_analyzed_run(run_id, None).await?;
                        let escalated = stored.unwrap_or_else(|| bundle.analyzed.clone());
                        pipeline::record_operator_escalation(&state, &escalated).await;
                        // The person who sent the note is on the companion, so nobody waits on
                        // this request for the result. The alert goes out in the background and
                        // its outcome is kept on the note in this server's Inbox.
                        let alert_state = state.clone();
                        let alert_feedback = fb.clone();
                        tokio::spawn(async move {
                            pipeline::notify_operator_escalation(
                                &alert_state,
                                &escalated,
                                &alert_feedback,
                            )
                            .await;
                        });
                    }
                }
            }
        }

        run_ids.push(run_id);
    }

    state
        .audit_event(
            &auth.actor,
            Some(&batch.department_id),
            "sync.batch_ingested",
            "sync_batch",
            &batch.source_host_id,
            json!({
                "source_host_id": batch.source_host_id,
                "source_user_id": batch.source_user_id,
                "synced": run_ids.len(),
                "run_ids": run_ids,
            }),
        )
        .await?;

    Ok(Json(SyncBatchResponse {
        synced: run_ids.len(),
        run_ids,
    })
    .into_response())
}

async fn trigger_sync(
    State(state): State<AppState>,
    auth: AuthContext,
) -> Result<Json<SyncFlushReport>, ApiError> {
    auth.require_scope(RoleScope::Operator)?;
    let report = flush_outbox_once(&state).await.map_err(|err| {
        state.report_problem(ProblemKind::Database, &err.to_string());
        ApiError::Internal(err.to_string())
    })?;
    Ok(Json(report))
}

#[derive(Debug, Default, Deserialize)]
struct ListRunsQuery {
    department_id: Option<String>,
    user_id: Option<String>,
    agent_id: Option<String>,
    host_id: Option<String>,
    deployment_mode: Option<DeploymentMode>,
    status: Option<VerdictStatus>,
    limit: Option<u32>,
    offset: Option<u32>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ListRunsResponse {
    pub runs: Vec<RunSummary>,
    pub total: usize,
}

async fn list_runs(
    State(state): State<AppState>,
    auth: AuthContext,
    Query(query): Query<ListRunsQuery>,
) -> Result<Json<ListRunsResponse>, ApiError> {
    auth.require_scope(RoleScope::Operator)?;

    let department_id = if auth.department_scope.is_some() {
        auth.department_scope.clone()
    } else {
        query.department_id
    };

    let filter = RunFilter {
        department_id,
        user_id: query.user_id,
        agent_id: query.agent_id,
        host_id: query.host_id,
        deployment_mode: query.deployment_mode,
        status: query.status,
        limit: query.limit,
        offset: query.offset,
    };

    let mut runs = state.store.list_runs(&filter).await?;
    // Operator keys see plain-language summaries only. Machine names, taxonomy,
    // and secret counts stay on the engineering side.
    if !auth.has_scope(RoleScope::Engineer) {
        for run in &mut runs {
            strip_operator_summary(run);
        }
    }
    let total = state.store.count_runs(&filter).await? as usize;
    Ok(Json(ListRunsResponse { runs, total }))
}

#[derive(Debug, Default, Deserialize)]
struct DailyStatsQuery {
    days: Option<u32>,
    department_id: Option<String>,
}

/// One agent's line in the trend chart: a count for every day in `days`, oldest first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentDailyStats {
    pub agent_id: String,
    pub department_id: String,
    /// True for the row that counts the server's own sample runs.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sample: bool,
    pub runs: Vec<u64>,
    pub flagged: Vec<u64>,
    /// Clean runs where at least one outside tool result was checked, and clean runs
    /// recorded before FailureMode counted what it checked.
    pub verified: Vec<u64>,
    /// Clean runs where there was no outside tool result to check.
    pub nothing_to_check: Vec<u64>,
}

/// Every day's `runs` is `flagged + verified + nothing_to_check`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DailyTotals {
    pub runs: Vec<u64>,
    pub flagged: Vec<u64>,
    pub verified: Vec<u64>,
    pub nothing_to_check: Vec<u64>,
}

/// The answer to `GET /v1/stats/daily`. Every array is exactly as long as `days`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DailyStatsResponse {
    /// UTC dates as `YYYY-MM-DD`, oldest first, ending today.
    pub days: Vec<String>,
    pub agents: Vec<AgentDailyStats>,
    pub totals: DailyTotals,
}

const DEFAULT_STATS_DAYS: u32 = 14;
const MAX_STATS_DAYS: u32 = 90;

/// Runs per agent for each of the last `days` UTC days, split into flagged, verified and
/// nothing to check. A run is flagged when its verdict is anything other than healthy. A
/// clean run counts as nothing to check when no outside tool result was there to check, and
/// as verified otherwise. The counts come from one grouped query
/// over every stored run in the window, not from a page of the newest runs.
async fn daily_stats(
    State(state): State<AppState>,
    auth: AuthContext,
    Query(query): Query<DailyStatsQuery>,
) -> Result<Json<DailyStatsResponse>, ApiError> {
    auth.require_scope(RoleScope::Operator)?;

    // The same rule as the run list: a key tied to a department only ever sees that one.
    let department_id = if auth.department_scope.is_some() {
        auth.department_scope.clone()
    } else {
        query.department_id
    };

    let day_count = query
        .days
        .unwrap_or(DEFAULT_STATS_DAYS)
        .clamp(1, MAX_STATS_DAYS) as usize;
    let today = Utc::now().date_naive();
    let first_day = today - chrono::Duration::days(day_count as i64 - 1);
    let days: Vec<String> = (0..day_count)
        .map(|offset| (first_day + chrono::Duration::days(offset as i64)).to_string())
        .collect();
    let since = first_day
        .and_hms_opt(0, 0, 0)
        .map(|start| start.and_utc())
        .unwrap_or_else(Utc::now);

    let counts = state
        .store
        .daily_run_counts(since, department_id.as_deref())
        .await?;

    let mut agents: BTreeMap<(String, String, bool), AgentDailyStats> = BTreeMap::new();
    let mut totals = DailyTotals {
        runs: vec![0; day_count],
        flagged: vec![0; day_count],
        verified: vec![0; day_count],
        nothing_to_check: vec![0; day_count],
    };
    for count in counts {
        // A run stamped later than today (a sender with a fast clock) has no column.
        let Some(index) = days.iter().position(|day| *day == count.day) else {
            continue;
        };
        let agent = agents
            .entry((count.department_id.clone(), count.agent_id.clone(), count.sample))
            .or_insert_with(|| AgentDailyStats {
                agent_id: count.agent_id.clone(),
                department_id: count.department_id.clone(),
                sample: count.sample,
                runs: vec![0; day_count],
                flagged: vec![0; day_count],
                verified: vec![0; day_count],
                nothing_to_check: vec![0; day_count],
            });
        let verified = count
            .runs
            .saturating_sub(count.flagged)
            .saturating_sub(count.nothing_to_check);
        agent.runs[index] += count.runs;
        agent.flagged[index] += count.flagged;
        agent.verified[index] += verified;
        agent.nothing_to_check[index] += count.nothing_to_check;
        totals.runs[index] += count.runs;
        totals.flagged[index] += count.flagged;
        totals.verified[index] += verified;
        totals.nothing_to_check[index] += count.nothing_to_check;
    }

    Ok(Json(DailyStatsResponse {
        days,
        agents: agents.into_values().collect(),
        totals,
    }))
}

fn strip_operator_summary(summary: &mut RunSummary) {
    summary.identity.host_id.clear();
    summary.failure_codes.clear();
    summary.secrets_scrubbed = 0;
    summary.has_critic = false;
    summary.confidence = 0.0;
}

fn strip_operator_detail(analyzed: &mut AnalyzedRun) {
    analyzed.run.spans.clear();
    analyzed.run.final_output = serde_json::Value::Null;
    analyzed.run.attributes.clear();
    analyzed.run.mission_override = None;
    analyzed.run.identity.host_id.clear();
    analyzed.tier1.findings.clear();
    analyzed.tier1.baseline_snapshot = None;
    analyzed.tier1.should_escalate_to_critic = false;
    analyzed.critic = None;
    analyzed.report.engineering.failure_codes.clear();
    analyzed.report.engineering.evidence_summary.clear();
    analyzed.report.engineering.span_ids.clear();
    analyzed.report.engineering.baseline = None;
    analyzed.report.engineering.tier1_findings.clear();
    analyzed.report.engineering.critic = None;
    analyzed.report.engineering.identity.host_id.clear();
    // Secret counts and categories, as the run list hides them: how many secrets a run held,
    // and of what kind, is engineering detail.
    analyzed.run.redaction_summary = Default::default();
    analyzed.report.engineering.redaction_summary = Default::default();
    analyzed.report.engineering.confidence = 0.0;
}

#[derive(Debug, Serialize, Deserialize)]
pub struct RunDetailResponse {
    pub analyzed: AnalyzedRun,
    pub feedback: Vec<RunFeedback>,
}

async fn get_run(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(id): Path<Uuid>,
) -> Result<Json<RunDetailResponse>, ApiError> {
    auth.require_scope(RoleScope::Operator)?;

    let mut analyzed = state
        .store
        .get_analyzed_run(id, auth.department_scope.as_deref())
        .await?
        .ok_or_else(|| ApiError::NotFound(format!("run {id} not found")))?;

    let feedback = state
        .store
        .list_feedback(id, auth.department_scope.as_deref())
        .await?;

    if !auth.has_scope(RoleScope::Engineer) {
        strip_operator_detail(&mut analyzed);
    }

    Ok(Json(RunDetailResponse { analyzed, feedback }))
}

#[derive(Debug, Default, Deserialize)]
struct ReportQuery {
    audience: Option<String>,
    format: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReportAudience {
    Operator,
    Engineering,
    Both,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReportFormat {
    Json,
    Markdown,
    Cli,
    Slack,
}

async fn get_run_report(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(id): Path<Uuid>,
    Query(query): Query<ReportQuery>,
) -> Result<Response, ApiError> {
    let audience = match query
        .audience
        .as_deref()
        .unwrap_or("both")
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "operator" => ReportAudience::Operator,
        "engineering" => ReportAudience::Engineering,
        "both" => ReportAudience::Both,
        other => {
            return Err(ApiError::BadRequest(format!(
                "invalid audience '{other}'; expected operator, engineering, or both"
            )));
        }
    };

    let format = match query
        .format
        .as_deref()
        .unwrap_or("json")
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "json" => ReportFormat::Json,
        "markdown" | "md" => ReportFormat::Markdown,
        "cli" | "text" => ReportFormat::Cli,
        "slack" => ReportFormat::Slack,
        other => {
            return Err(ApiError::BadRequest(format!(
                "invalid format '{other}'; expected json, markdown, cli, or slack"
            )));
        }
    };

    match audience {
        ReportAudience::Operator => auth.require_scope(RoleScope::Operator)?,
        ReportAudience::Engineering | ReportAudience::Both => {
            if state.require_auth || auth.authenticated {
                auth.require_scope(RoleScope::Engineer)?;
            } else {
                auth.require_scope(RoleScope::Operator)?;
            }
        }
    }

    let analyzed = state
        .store
        .get_analyzed_run(id, auth.department_scope.as_deref())
        .await?
        .ok_or_else(|| ApiError::NotFound(format!("run {id} not found")))?;

    let dashboard_run_url = state
        .webhook_config
        .dashboard_url
        .as_deref()
        .map(|base| format!("{}/runs/{}", base.trim_end_matches('/'), analyzed.run.id));
    let issue_ctx = match compute_issue_fingerprint(&analyzed.run, &analyzed.report) {
        Some(fp) => state.store.get_issue(&fp).await?.map(|issue| IssueContext {
            fingerprint: issue.fingerprint,
            occurrence_count: issue.occurrence_count,
            is_new: issue.occurrence_count == 1,
            escalated: false,
        }),
        None => None,
    };

    let response = match (audience, format) {
        (ReportAudience::Operator, ReportFormat::Json) => Json(json!({
            "run_id": analyzed.report.run_id,
            "status": analyzed.report.status,
            "generated_at": analyzed.report.generated_at,
            "operator": analyzed.report.operator,
        }))
        .into_response(),
        (ReportAudience::Engineering, ReportFormat::Json) => {
            Json(render_incident_bundle_json(&analyzed)).into_response()
        }
        (ReportAudience::Both, ReportFormat::Json) => Json(&analyzed.report).into_response(),
        (ReportAudience::Operator, ReportFormat::Markdown) => text_response(
            render_operator_markdown_with_rules(&analyzed.report, &analyzed.run, analyzed.tier1.coverage.as_ref()),
            "text/markdown; charset=utf-8",
        ),
        (ReportAudience::Engineering, ReportFormat::Markdown) => text_response(
            render_engineering_markdown(&analyzed.report, &analyzed.run),
            "text/markdown; charset=utf-8",
        ),
        (ReportAudience::Both, ReportFormat::Markdown) => {
            let combined = format!(
                "{}\n---\n\n{}",
                render_operator_markdown_with_rules(&analyzed.report, &analyzed.run, analyzed.tier1.coverage.as_ref()),
                render_engineering_markdown(&analyzed.report, &analyzed.run)
            );
            text_response(combined, "text/markdown; charset=utf-8")
        }
        (ReportAudience::Operator, ReportFormat::Cli) => text_response(
            render_cli_operator_caveat(&analyzed.report),
            "text/plain; charset=utf-8",
        ),
        (ReportAudience::Engineering, ReportFormat::Cli) => text_response(
            render_engineering_markdown(&analyzed.report, &analyzed.run),
            "text/plain; charset=utf-8",
        ),
        (ReportAudience::Both, ReportFormat::Cli) => {
            let combined = format!(
                "{}\n\n{}",
                render_cli_operator_caveat(&analyzed.report),
                render_engineering_markdown(&analyzed.report, &analyzed.run)
            );
            text_response(combined, "text/plain; charset=utf-8")
        }
        (ReportAudience::Operator, ReportFormat::Slack) => {
            let mut payload = render_slack_operator_payload(
                &analyzed.report,
                &analyzed.run,
                dashboard_run_url.as_deref(),
                issue_ctx.as_ref(),
            );
            let settings = state.integration_settings().await.unwrap_or_default();
            apply_slack_template(&mut payload, &settings.slack_template);
            Json(payload).into_response()
        }
        (ReportAudience::Engineering, ReportFormat::Slack) => {
            let mut payload = render_slack_engineering_payload(
                &analyzed.report,
                &analyzed.run,
                dashboard_run_url.as_deref(),
                issue_ctx.as_ref(),
            );
            let settings = state.integration_settings().await.unwrap_or_default();
            apply_slack_template(&mut payload, &settings.slack_template);
            Json(payload).into_response()
        }
        (ReportAudience::Both, ReportFormat::Slack) => {
            let mut payload = render_slack_webhook_payload(
                &analyzed.report,
                &analyzed.run,
                dashboard_run_url.as_deref(),
            );
            let settings = state.integration_settings().await.unwrap_or_default();
            apply_slack_template(&mut payload, &settings.slack_template);
            Json(payload).into_response()
        }
    };

    Ok(response)
}

#[derive(Debug, Deserialize)]
pub struct AddFeedbackRequest {
    pub kind: FeedbackKind,
    #[serde(default)]
    pub note: Option<String>,
    #[serde(default)]
    pub actor: Option<String>,
}

/// The saved feedback. For a "Send to Engineering" note it also says whether Engineering was
/// alerted, so the dashboard can tell the person the truth.
#[derive(Debug, Serialize, Deserialize)]
pub struct FeedbackResponse {
    #[serde(flatten)]
    pub feedback: RunFeedback,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notification: Option<NotificationOutcome>,
    /// Set when the note was saved but did something less than it does for an engineer,
    /// in words to show the person.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limited: Option<String>,
}

async fn add_feedback(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(id): Path<Uuid>,
    Json(req): Json<AddFeedbackRequest>,
) -> Result<(StatusCode, Json<FeedbackResponse>), ApiError> {
    auth.require_scope(RoleScope::Operator)?;

    let actor = if auth.authenticated {
        auth.actor.clone()
    } else {
        req.actor
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|a| state.redactor.scrub_str(a).0)
            .unwrap_or_else(|| auth.actor.clone())
    };

    // Scrub operator note before persistence so no accidental secrets enter storage.
    let scrubbed_note = req.note.map(|n| state.redactor.scrub_str(&n).0);

    let feedback = RunFeedback {
        run_id: id,
        kind: req.kind,
        note: scrubbed_note,
        actor,
        created_at: Utc::now(),
    };

    // Only the first note on a run opens or reopens an issue; later notes just add to it.
    let is_escalation = feedback.kind == FeedbackKind::EscalateToEngineering;
    let first_escalation = is_escalation
        && !state
            .store
            .list_feedback(id, auth.department_scope.as_deref())
            .await?
            .iter()
            .any(|f| f.kind == FeedbackKind::EscalateToEngineering);

    state
        .store
        .add_feedback(&feedback, auth.department_scope.as_deref())
        .await?;

    let mut notification = None;
    let mut limited = None;

    if let Some(analyzed) = state
        .store
        .get_analyzed_run(id, auth.department_scope.as_deref())
        .await?
    {
        state
            .audit_event(
                &auth.actor,
                Some(&analyzed.run.identity.department_id),
                "run.feedback_added",
                "run",
                &id.to_string(),
                json!({
                    "kind": feedback.kind,
                    "actor": feedback.actor,
                }),
            )
            .await?;

        if feedback.kind == FeedbackKind::ExpectedBehavior {
            // "This was expected" stops the same pattern from being flagged for everyone, so
            // it takes an engineer key. An operator's note is saved and shown, nothing more.
            if analyzed.run.is_sample() {
                // A sample run exists to show a catch. Nothing learned from it may quiet
                // the next one.
                limited = Some(
                    "Saved. This is a sample run, so nothing was changed: the same sample will be flagged again."
                        .to_string(),
                );
            } else if auth.has_scope(RoleScope::Engineer) {
                auto_tune_from_expected_behavior(&state, &analyzed, &feedback).await;
            } else {
                limited = Some(
                    "Saved. This key cannot stop the pattern from being flagged again; an engineer can do that from the run or the Inbox.".to_string(),
                );
            }
        }

        if first_escalation {
            pipeline::record_operator_escalation(&state, &analyzed).await;
        }

        // A note on a sample run is saved and shown here, and goes no further: no alert, no
        // ticket, nothing sent to the hub.
        if analyzed.run.is_sample() {
            if is_escalation {
                limited = Some(
                    "Saved. This is a sample run, so no alert was sent and nothing went to a hub."
                        .to_string(),
                );
            }
            return Ok((
                StatusCode::CREATED,
                Json(FeedbackResponse {
                    feedback,
                    notification: None,
                    limited,
                }),
            ));
        }

        // Queue the note for the hub before the alert is sent, so a slow alert channel can
        // never keep it from being synced.
        if state.sync_config.is_some() {
            let all_feedback = state
                .store
                .list_feedback(id, auth.department_scope.as_deref())
                .await?;
            let bundle = SyncBundle {
                analyzed: analyzed.clone(),
                feedback: all_feedback,
            };
            state.store.enqueue_sync_bundle(&bundle).await?;
        }

        if first_escalation {
            notification =
                Some(pipeline::notify_operator_escalation(&state, &analyzed, &feedback).await);
        }
    }

    if is_escalation && !first_escalation {
        let mut outcome = NotificationOutcome::not_repeated();
        outcome.queued_for_hub = state.sync_config.is_some();
        notification = Some(outcome);
    }

    Ok((
        StatusCode::CREATED,
        Json(FeedbackResponse {
            feedback,
            notification,
            limited,
        }),
    ))
}

#[derive(Debug, Default, Deserialize)]
struct DepartmentQuery {
    department_id: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ListContractsResponse {
    pub contracts: Vec<MissionContract>,
}

async fn list_contracts(
    State(state): State<AppState>,
    auth: AuthContext,
    Query(query): Query<DepartmentQuery>,
) -> Result<Json<ListContractsResponse>, ApiError> {
    auth.require_scope(RoleScope::Engineer)?;

    let dept_filter = auth
        .department_scope
        .as_deref()
        .or(query.department_id.as_deref());
    let contracts = state.store.list_contracts(dept_filter).await?;
    Ok(Json(ListContractsResponse { contracts }))
}

async fn get_contract(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(agent_id): Path<String>,
    Query(query): Query<DepartmentQuery>,
) -> Result<Json<MissionContract>, ApiError> {
    auth.require_scope(RoleScope::Engineer)?;

    let dept = match &auth.department_scope {
        Some(scoped) => {
            if let Some(requested) = query.department_id.as_deref() {
                auth.enforce_department(requested)?;
            }
            scoped.as_str()
        }
        None => query
            .department_id
            .as_deref()
            .unwrap_or(&state.default_department),
    };

    let contract = state
        .store
        .get_contract(dept, &agent_id)
        .await?
        .ok_or_else(|| {
            ApiError::NotFound(format!(
                "mission contract for agent '{agent_id}' in department '{dept}' not found"
            ))
        })?;

    Ok(Json(contract))
}

#[derive(Debug, Default, Deserialize)]
struct UpsertContractQuery {
    /// `true` works out what would be saved and saves nothing.
    #[serde(default)]
    dry_run: bool,
}

/// What `PUT /v1/contracts/{agent_id}?dry_run=true` answers: the contract exactly as a save
/// would store it, the one saved now, and every way the new one is looser.
#[derive(Debug, Serialize, Deserialize)]
pub struct ContractDryRun {
    pub dry_run: bool,
    pub would_save: MissionContract,
    pub existing: Option<MissionContract>,
    pub loosens: Vec<String>,
    /// The fields the scrubber changed before the contract was compared or stored.
    #[serde(default)]
    pub scrubbed: Vec<String>,
}

/// The response header a save answers with when the scrubber changed something: the names
/// of the fields, separated by commas.
pub const SCRUBBED_FIELDS_HEADER: &str = "x-failuremode-scrubbed-fields";

/// One contract save at a time. A save that names the `save_contract` tool compares the
/// contract stored now with the one its preview showed and then writes; holding this for
/// both makes them one step, so of two saves made at once the second sees the first.
static CONTRACT_SAVES: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// The words a refused loosening starts with. The tool server looks for them.
pub const LOOSENING_REFUSED: &str = "This would loosen the contract";

async fn upsert_contract(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(agent_id): Path<String>,
    Query(query): Query<UpsertContractQuery>,
    headers: HeaderMap,
    Json(mut contract): Json<MissionContract>,
) -> Result<Response, ApiError> {
    auth.require_scope(RoleScope::Engineer)?;
    let tool = setup_tool(&headers).filter(|tool| *tool == "save_contract");

    if agent_id.trim().is_empty() {
        return Err(ApiError::BadRequest(
            "agent_id path parameter must not be empty".to_string(),
        ));
    }

    contract.agent_id = agent_id;
    if contract.department.trim().is_empty() {
        contract.department = auth
            .department_scope
            .clone()
            .unwrap_or_else(|| state.default_department.clone());
    }

    auth.enforce_department(&contract.department)?;

    // Every text field is scrubbed before the contract is compared, stored or passed into a
    // critic prompt, whoever is saving it. What is stored is what a preview showed.
    if contract.clauses.len() > 8 {
        return Err(ApiError::BadRequest(
            "A mission contract can hold at most 8 additional sections.".into(),
        ));
    }
    contract.clauses.retain(|clause| !clause.instructions.trim().is_empty());
    // A name with a secret in it is refused, by whoever saves. A name is shown in lists,
    // in addresses and in logs, so storing it with the secret blanked out would only hide
    // that the secret was sent.
    if let Some(field) = crate::triage::secret_in_a_name(&state.redactor, &contract) {
        return Err(ApiError::BadRequest(format!(
            "The {field} holds something FailureMode recognises as a secret, such as a key or a password. A contract's {field} is a name that is shown in lists, addresses and logs, so the contract was not saved. Use a name with no secret in it. Nothing was saved."
        )));
    }
    if let Some(too_large) = crate::triage::contract_too_large(&contract) {
        return Err(ApiError::BadRequest(format!("{too_large} Nothing was saved.")));
    }
    let scrubbed = scrub_contract_text(&state.redactor, &mut contract);
    for clause in &mut contract.clauses {
        if clause.name.chars().count() > 80 {
            clause.name = clause.name.chars().take(80).collect();
        }
    }
    auth.enforce_department(&contract.department)?;

    // The contract stored now is read, compared and replaced as one step.
    let _one_save_at_a_time = if query.dry_run {
        None
    } else {
        Some(CONTRACT_SAVES.lock().await)
    };

    // A dry run and a save made by the tool server both need the contract saved now: the
    // first to show the difference, the second because a save by an agent is checked against it and refused when it
    // takes something away or adds a rule that it recognises as cancelling one.
    // A person saving from the dashboard is not held to that, so nothing is read for them.
    let existing = if query.dry_run || tool.is_some() {
        state
            .store
            .get_contract(&contract.department, &contract.agent_id)
            .await?
    } else {
        None
    };
    let loosens = existing
        .as_ref()
        .and_then(|current| validate_contract_not_loosened(current, &contract).err())
        .unwrap_or_default();

    if query.dry_run {
        return Ok(Json(ContractDryRun {
            dry_run: true,
            would_save: contract,
            existing,
            loosens,
            scrubbed,
        })
        .into_response());
    }

    let mut details = json!({
        "department": contract.department,
        "agent_id": contract.agent_id,
        "risk_tier": contract.risk_tier,
        "data_classification": contract.data_classification,
    });
    let mut actor = auth.actor.clone();
    if let Some(tool) = tool {
        // The tool has to say which contract its preview showed. Without that there is no
        // telling whether the person saw the contract this save would replace.
        let expected = headers
            .get(EXPECTED_CONTRACT_HEADER)
            .and_then(|value| value.to_str().ok())
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| {
                ApiError::BadRequest(format!(
                    "A save by the save_contract tool has to name the contract its preview showed, in the `{EXPECTED_CONTRACT_HEADER}` header. Nothing was saved."
                ))
            })?;
        if expected != contract_state_hash(existing.as_ref()) {
            return Err(ApiError::Conflict(
                "The contract changed after the preview, so nothing was saved.".to_string(),
            ));
        }
        if !loosens.is_empty() {
            return Err(ApiError::Conflict(format!(
                "{LOOSENING_REFUSED}, so nothing was saved: {}. {A_PERSON_CAN_CHANGE_THIS}",
                loosens.join("; ")
            )));
        }
        actor = setup_tool_actor(&auth);
        details["tool"] = json!(tool);
        details["change"] = json!(if existing.is_some() { "updated" } else { "created" });
        details["fields_changed"] = json!(contract_fields_changed(existing.as_ref(), &contract));
    }
    if !scrubbed.is_empty() {
        details["fields_scrubbed"] = json!(scrubbed);
    }

    if tool.is_some() {
        // The store compares the contract it holds with the one this save was checked
        // against and writes only if they are the same, as one step in the database. So a
        // save by another process on the same database, made since `existing` was read,
        // is seen here and nothing is written over it.
        let saved = state
            .store
            .save_contract_if_unchanged(&contract, existing.as_ref())
            .await?;
        if !saved {
            return Err(ApiError::Conflict(
                "The contract changed after the preview, so nothing was saved.".to_string(),
            ));
        }
    } else {
        state.store.save_contract(&contract).await?;
    }

    state
        .audit_event(
            &actor,
            Some(&contract.department),
            "contract.upserted",
            "mission_contract",
            &format!("{}/{}", contract.department, contract.agent_id),
            details,
        )
        .await?;

    let mut response = Json(contract).into_response();
    if !scrubbed.is_empty() {
        if let Ok(value) = scrubbed.join(",").parse() {
            response.headers_mut().insert(SCRUBBED_FIELDS_HEADER, value);
        }
    }
    Ok(response)
}

/// Why a setup tool's request to delete a contract is refused.
pub const A_SETUP_TOOL_CANNOT_DELETE: &str = "The setup tools cannot delete a contract. A person can, in the dashboard under Agents. Nothing was deleted.";

/// Removes an agent's contract. The same people who may save it from the dashboard may
/// delete it. The agent's runs are kept; its next run is judged without a contract.
async fn delete_contract(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(agent_id): Path<String>,
    Query(query): Query<DepartmentQuery>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, ApiError> {
    auth.require_scope(RoleScope::Engineer)?;
    if setup_tool(&headers).is_some() {
        return Err(ApiError::Forbidden(A_SETUP_TOOL_CANNOT_DELETE.to_string()));
    }

    let department = query
        .department_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .or_else(|| auth.department_scope.clone())
        .unwrap_or_else(|| state.default_department.clone());
    auth.enforce_department(&department)?;

    // Not while a save of a contract is between its check and its write.
    let _one_change_at_a_time = CONTRACT_SAVES.lock().await;
    let removed = state
        .store
        .delete_contract(&department, &agent_id)
        .await?
        .ok_or_else(|| {
            ApiError::NotFound(format!(
                "There is no saved contract for agent '{agent_id}' in department '{department}', so nothing was deleted."
            ))
        })?;

    state
        .audit_event(
            &auth.actor,
            Some(&department),
            "contract.deleted",
            "mission_contract",
            &format!("{department}/{agent_id}"),
            json!({
                "department": department,
                "agent_id": agent_id,
                "risk_tier": removed.risk_tier,
                "data_classification": removed.data_classification,
                "contract": removed,
            }),
        )
        .await?;

    Ok(Json(json!({
        "deleted": true,
        "department": department,
        "agent_id": agent_id,
    })))
}

/// The names of the top-level contract fields that differ between the saved contract and
/// the new one. Every field of a new contract counts as changed. Names only: the audit log
/// says what changed without repeating the mission text.
pub fn contract_fields_changed(
    existing: Option<&MissionContract>,
    candidate: &MissionContract,
) -> Vec<String> {
    let new = serde_json::to_value(candidate).unwrap_or_default();
    let old = existing
        .map(|contract| serde_json::to_value(contract).unwrap_or_default())
        .unwrap_or_default();
    let Some(fields) = new.as_object() else {
        return Vec::new();
    };
    fields
        .iter()
        .filter(|(name, value)| old.get(name.as_str()) != Some(value))
        .map(|(name, _)| name.clone())
        .collect()
}

const NO_SAMPLES_ON_A_HUB: &str = "A team hub has no sample runs. Samples are made and removed on a companion on your own computer. Every run on this hub came from an agent, whatever the agent is called.";

#[derive(Debug, Default, Deserialize)]
struct AddSampleRuns {
    #[serde(default)]
    set: crate::sample_runs::SampleSet,
}

/// Makes sample runs. This is the only way a sample comes to exist: the server builds the
/// runs itself and sends them through the same checks and storage as any run, with the
/// sample mark set. The dashboard's "Add sample runs" button and the tool server's
/// `prove_it_works` both call it. A team hub refuses.
async fn add_sample_runs(
    State(state): State<AppState>,
    auth: AuthContext,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Result<Response, ApiError> {
    auth.require_scope(RoleScope::Engineer)?;
    auth.require_hub_wide("sample runs")?;
    if state.mode != ServerMode::Local {
        return Err(ApiError::Conflict(format!("{NO_SAMPLES_ON_A_HUB} Nothing was added.")));
    }
    let wanted: AddSampleRuns = if body.iter().all(u8::is_ascii_whitespace) {
        AddSampleRuns::default()
    } else {
        serde_json::from_slice(&body).map_err(|_| {
            ApiError::BadRequest(
                "The request could not be read. Send {\"set\": \"hidden_failure\"} for one sample run or {\"set\": \"three\"} for three. Nothing was added.".to_string(),
            )
        })?
    };
    if state.capture_pause.is_paused() {
        return Err(ApiError::Conflict(
            "Recording is paused, so no sample run was made. Run `failuremode resume`, then try again. Nothing was added.".to_string(),
        ));
    }

    let tool = setup_tool(&headers).filter(|tool| *tool == "prove_it_works");
    let mut runs = Vec::new();
    for run in crate::sample_runs::build(wanted.set, Utc::now()) {
        let analyzed = pipeline::analyze_and_store_sample(&state, run).await?;
        let mut details = json!({
            "agent_id": analyzed.run.identity.agent_id,
            "verdict_status": analyzed.report.status,
            "failure_codes": analyzed.report.engineering.failure_codes,
            "sample": true,
        });
        let actor = match tool {
            Some(tool) => {
                details["tool"] = json!(tool);
                setup_tool_actor(&auth)
            }
            None => auth.actor.clone(),
        };
        state
            .audit_event(
                &actor,
                Some(&analyzed.run.identity.department_id),
                "run.ingested",
                "run",
                &analyzed.run.id.to_string(),
                details,
            )
            .await?;
        runs.push(analyzed);
    }
    Ok((StatusCode::CREATED, Json(json!({ "added": runs.len(), "runs": runs }))).into_response())
}

/// How many sample runs there are.
async fn count_sample_runs(
    State(state): State<AppState>,
    auth: AuthContext,
) -> Result<Json<serde_json::Value>, ApiError> {
    auth.require_scope(RoleScope::Operator)?;
    let runs = if state.mode == ServerMode::Local {
        state.store.count_sample_runs().await?
    } else {
        0
    };
    Ok(Json(json!({ "runs": runs })))
}

/// Takes the sample runs out again: the runs that carry the sample mark, the notes on them
/// and the issues they opened. No other run is touched, whatever its agent is called.
async fn delete_sample_runs(
    State(state): State<AppState>,
    auth: AuthContext,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, ApiError> {
    auth.require_scope(RoleScope::Engineer)?;
    auth.require_hub_wide("sample runs")?;
    if state.mode != ServerMode::Local {
        return Err(ApiError::Conflict(format!("{NO_SAMPLES_ON_A_HUB} Nothing was removed.")));
    }

    let removed = state.store.delete_sample_runs().await?;
    let mut details = json!({
        "runs_removed": removed.runs,
        "issues_removed": removed.issues,
    });
    let actor = match setup_tool(&headers).filter(|tool| *tool == "prove_it_works") {
        Some(tool) => {
            details["tool"] = json!(tool);
            setup_tool_actor(&auth)
        }
        None => auth.actor.clone(),
    };
    state
        .audit_event(
            &actor,
            None,
            "sample_runs.removed",
            "sample_runs",
            "all",
            details,
        )
        .await?;

    Ok(Json(json!({
        "runs_removed": removed.runs,
        "issues_removed": removed.issues,
    })))
}

async fn fleet_summary(
    State(state): State<AppState>,
    auth: AuthContext,
    Query(query): Query<DepartmentQuery>,
) -> Result<Json<FleetSummary>, ApiError> {
    auth.require_scope(RoleScope::Engineer)?;

    let dept = auth
        .department_scope
        .as_deref()
        .or(query.department_id.as_deref());
    let summary = state.store.get_fleet_summary(dept).await?;
    Ok(Json(summary))
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ListIssuesResponse {
    pub issues: Vec<TrackedIssue>,
    pub total: usize,
    /// "Send to Engineering" notes keyed by issue fingerprint, newest first.
    #[serde(default)]
    pub escalations: BTreeMap<String, Vec<InboxEscalation>>,
    /// Fingerprints of issues a person is waiting on.
    #[serde(default)]
    pub needs_attention: Vec<String>,
    /// Issues that look like the same problem on more than one agent.
    #[serde(default)]
    pub similar_groups: Vec<SimilarGroup>,
}

async fn list_issues(
    State(state): State<AppState>,
    auth: AuthContext,
    Query(query): Query<DepartmentQuery>,
) -> Result<Json<ListIssuesResponse>, ApiError> {
    auth.require_scope(RoleScope::Engineer)?;

    let dept = auth
        .department_scope
        .as_deref()
        .or(query.department_id.as_deref());
    let inbox = build_inbox(state.store.as_ref(), dept).await?;
    let total = inbox.issues.len();
    Ok(Json(ListIssuesResponse {
        issues: inbox.issues,
        total,
        escalations: inbox.escalations,
        needs_attention: inbox.needs_attention,
        similar_groups: inbox.similar_groups,
    }))
}

#[derive(Debug, Deserialize)]
struct UpdateIssueStatusRequest {
    status: IssueStatus,
    #[serde(default)]
    resolution_note: Option<String>,
}

async fn update_issue_status(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(fingerprint): Path<String>,
    Json(req): Json<UpdateIssueStatusRequest>,
) -> Result<Json<TrackedIssue>, ApiError> {
    auth.require_scope(RoleScope::Engineer)?;

    let scrubbed_note = req
        .resolution_note
        .as_deref()
        .map(|n| state.redactor.scrub_str(n).0);

    let updated = state
        .store
        .update_issue_status(
            &fingerprint,
            req.status,
            scrubbed_note.as_deref(),
            auth.department_scope.as_deref(),
        )
        .await?
        .ok_or_else(|| ApiError::NotFound(format!("issue '{fingerprint}' not found")))?;

    state
        .audit_event(
            &auth.actor,
            Some(&updated.department_id),
            "issue.status_updated",
            "issue",
            &fingerprint,
            json!({
                "status": updated.status,
                "resolution_note": updated.resolution_note,
            }),
        )
        .await?;

    Ok(Json(updated))
}

async fn get_issue_triage(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(fingerprint): Path<String>,
) -> Result<Json<TriageRecommendation>, ApiError> {
    auth.require_scope(RoleScope::Engineer)?;

    let issue = state
        .store
        .get_issue(&fingerprint)
        .await?
        .ok_or_else(|| ApiError::NotFound(format!("issue '{fingerprint}' not found")))?;
    auth.enforce_department(&issue.department_id)?;

    let contract = state
        .store
        .get_contract(&issue.department_id, &issue.agent_id)
        .await?;
    let fleet_issues = state
        .store
        .list_issues(Some(&issue.department_id))
        .await?;

    Ok(Json(crate::triage::classify_issue_triage(
        &issue,
        contract.as_ref(),
        &fleet_issues,
    )))
}

#[derive(Debug, Deserialize)]
struct PostTriageRequest {
    classification: TriageClassification,
    note: String,
    #[serde(default)]
    draft_pr_url: Option<String>,
}

async fn post_issue_triage(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(fingerprint): Path<String>,
    Json(req): Json<PostTriageRequest>,
) -> Result<Json<TrackedIssue>, ApiError> {
    auth.require_scope(RoleScope::Engineer)?;

    let scrubbed_note = state.redactor.scrub_str(&req.note).0;
    let scrubbed_pr = req
        .draft_pr_url
        .as_deref()
        .map(|u| state.redactor.scrub_str(u).0);

    let updated = state
        .store
        .record_triage_note(
            &fingerprint,
            req.classification,
            &scrubbed_note,
            scrubbed_pr.as_deref(),
            auth.department_scope.as_deref(),
        )
        .await?
        .ok_or_else(|| ApiError::NotFound(format!("issue '{fingerprint}' not found")))?;

    state
        .audit_event(
            &auth.actor,
            Some(&updated.department_id),
            "issue.triaged",
            "issue",
            &fingerprint,
            json!({
                "classification": req.classification,
                "draft_pr_url": updated.draft_pr_url,
            }),
        )
        .await?;

    Ok(Json(updated))
}

async fn effective_integration_settings(state: &AppState) -> Result<IntegrationSettings, ApiError> {
    let mut cfg = state.integration_settings().await?;
    if cfg.slack_webhook_url.is_none() {
        cfg.slack_webhook_url = state.webhook_config.slack_webhook_url.clone();
    }
    if cfg.slack_operator_webhook_url.is_none() {
        cfg.slack_operator_webhook_url = state.webhook_config.slack_operator_webhook_url.clone();
    }
    if cfg.slack_engineering_webhook_url.is_none() {
        cfg.slack_engineering_webhook_url =
            state.webhook_config.slack_engineering_webhook_url.clone();
    }
    if cfg.slack_signing_secret.is_none() {
        cfg.slack_signing_secret = state.slack_signing_secret.clone();
    }
    if cfg.dashboard_url.is_none() {
        cfg.dashboard_url = state.webhook_config.dashboard_url.clone();
    }
    Ok(cfg)
}

async fn get_settings(
    State(state): State<AppState>,
    auth: AuthContext,
) -> Result<Json<PublicIntegrationSettings>, ApiError> {
    auth.require_scope(RoleScope::Engineer)?;
    let cfg = effective_integration_settings(&state).await?;
    let mut public = cfg.to_public();
    public.webhook_configured = state.webhook_config.webhook_url.is_some();
    public.second_look_set_at_start = state.model_set_at_start();
    Ok(Json(public))
}

#[derive(Debug, Default, Deserialize)]
struct UpdateSettingsRequest {
    slack_webhook_url: Option<String>,
    slack_operator_webhook_url: Option<String>,
    slack_engineering_webhook_url: Option<String>,
    slack_signing_secret: Option<String>,
    slack_template: Option<SlackTemplateConfig>,
    dashboard_url: Option<String>,
    linear_api_key: Option<String>,
    linear_team_id: Option<String>,
    linear_project_id: Option<String>,
    linear_auto_create: Option<bool>,
    desktop_notifications_enabled: Option<bool>,
    notification_click_opens_run: Option<bool>,
    second_look_enabled: Option<bool>,
    second_look_provider: Option<String>,
    second_look_model: Option<String>,
    second_look_url: Option<String>,
    second_look_api_key: Option<String>,
    second_look_every_run: Option<bool>,
}

const SECOND_LOOK_PROVIDERS: &[&str] = &["anthropic", "openai", "gemini"];

/// Lays the second-look fields of a settings request over the saved ones, and refuses a
/// combination that could not ask a model.
fn merge_second_look(
    saved: &mut fm_core::SecondLookSettings,
    req: &mut UpdateSettingsRequest,
) -> Result<(), ApiError> {
    if let Some(provider) = req.second_look_provider.take() {
        let provider = provider.trim().to_ascii_lowercase();
        if provider.is_empty() {
            saved.provider = None;
        } else if SECOND_LOOK_PROVIDERS.contains(&provider.as_str()) {
            saved.provider = Some(provider);
        } else {
            return Err(ApiError::BadRequest(
                "The second review provider must be anthropic, openai or gemini.".to_string(),
            ));
        }
    }
    merge_secret_field(&mut saved.model, req.second_look_model.take());
    if let Some(url) = req.second_look_url.take() {
        let url = url.trim();
        if url.is_empty() {
            saved.url = None;
        } else {
            let parsed = reqwest::Url::parse(url).ok().filter(|u| matches!(u.scheme(), "http" | "https") && u.host_str().is_some());
            if parsed.is_none() {
                return Err(ApiError::BadRequest(
                    "The second review address must start with http:// or https://.".to_string(),
                ));
            }
            saved.url = Some(url.to_string());
        }
    }
    merge_secret_field(&mut saved.api_key, req.second_look_api_key.take());
    if let Some(every_run) = req.second_look_every_run {
        saved.every_run = every_run;
    }
    if let Some(enabled) = req.second_look_enabled {
        saved.enabled = enabled;
    }
    if saved.enabled && !saved.is_ready() {
        return Err(ApiError::BadRequest(
            "Choose a provider and add its API key before you switch the second review on.".to_string(),
        ));
    }
    Ok(())
}

fn merge_secret_field(target: &mut Option<String>, incoming: Option<String>) {
    if let Some(val) = incoming {
        let trimmed = val.trim();
        if trimmed.is_empty() {
            *target = None;
        } else {
            *target = Some(trimmed.to_string());
        }
    }
}

async fn update_settings(
    State(state): State<AppState>,
    auth: AuthContext,
    Json(mut req): Json<UpdateSettingsRequest>,
) -> Result<Json<PublicIntegrationSettings>, ApiError> {
    auth.require_scope(RoleScope::Engineer)?;
    auth.require_hub_wide("hub-wide settings")?;

    let mut cfg = state.integration_settings().await?;
    let second_look_before = cfg.second_look.clone();
    merge_second_look(&mut cfg.second_look, &mut req)?;
    if cfg.second_look != second_look_before && state.model_set_at_start() {
        return Err(ApiError::BadRequest(
            "A model was chosen when FailureMode was started (--critic), and that one stays in charge. Start FailureMode without it to use the second review from the dashboard.".to_string(),
        ));
    }
    merge_secret_field(&mut cfg.slack_webhook_url, req.slack_webhook_url);
    merge_secret_field(
        &mut cfg.slack_operator_webhook_url,
        req.slack_operator_webhook_url,
    );
    merge_secret_field(
        &mut cfg.slack_engineering_webhook_url,
        req.slack_engineering_webhook_url,
    );
    merge_secret_field(&mut cfg.slack_signing_secret, req.slack_signing_secret);
    merge_secret_field(&mut cfg.dashboard_url, req.dashboard_url);
    merge_secret_field(&mut cfg.linear_api_key, req.linear_api_key);
    merge_secret_field(&mut cfg.linear_team_id, req.linear_team_id);
    merge_secret_field(&mut cfg.linear_project_id, req.linear_project_id);

    if let Some(mut tpl) = req.slack_template {
        tpl.header_prefix = state.redactor.scrub_str(&tpl.header_prefix).0;
        tpl.custom_footer = state.redactor.scrub_str(&tpl.custom_footer).0;
        cfg.slack_template = tpl;
    }
    if let Some(auto) = req.linear_auto_create {
        cfg.linear_auto_create = auto;
    }
    if let Some(desktop) = req.desktop_notifications_enabled {
        cfg.desktop_notifications_enabled = desktop;
    }
    if let Some(opens_run) = req.notification_click_opens_run {
        cfg.notification_click_opens_run = opens_run;
    }

    state.store.save_integration_settings(&cfg).await?;
    let merged = effective_integration_settings(&state).await?;

    state
        .audit_event(
            &auth.actor,
            auth.department_scope.as_deref(),
            "settings.updated",
            "settings",
            "integrations",
            json!({
                "slack_operator_configured": merged.slack_operator_webhook_url.is_some(),
                "slack_engineering_configured": merged.slack_engineering_webhook_url.is_some(),
                "linear_configured": merged.linear_api_key.is_some(),
                "desktop_notifications_enabled": merged.desktop_notifications_enabled,
                "notification_click_opens_run": merged.notification_click_opens_run,
                "second_look_enabled": merged.second_look.enabled,
                "second_look_provider": merged.second_look.provider,
                "second_look_every_run": merged.second_look.every_run,
            }),
        )
        .await?;

    let mut public = merged.to_public();
    public.webhook_configured = state.webhook_config.webhook_url.is_some();
    public.second_look_set_at_start = state.model_set_at_start();
    Ok(Json(public))
}

#[derive(Debug, Default, Deserialize)]
struct TestSlackRequest {
    #[serde(default)]
    audience: Option<String>,
    #[serde(default)]
    dry_run: bool,
}

async fn test_slack_settings(
    State(state): State<AppState>,
    auth: AuthContext,
    Json(req): Json<TestSlackRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    auth.require_scope(RoleScope::Engineer)?;
    auth.require_hub_wide("or test hub-wide Slack settings")?;
    let cfg = effective_integration_settings(&state).await?;
    let audience = req
        .audience
        .as_deref()
        .unwrap_or("operator")
        .to_ascii_lowercase();

    let mut payload = json!({
        "text": format!("FailureMode test alert ({audience})"),
        "blocks": [
            {
                "type": "header",
                "text": { "type": "plain_text", "text": format!("FailureMode Test Alert ({audience})") }
            },
            {
                "type": "section",
                "text": { "type": "mrkdwn", "text": "*What happened:* This is a test alert verifying your FailureMode Slack integration." }
            },
            {
                "type": "section",
                "text": { "type": "mrkdwn", "text": "*Impact:* No live incident — your channel is connected and ready for silent-failure alerts." }
            },
            {
                "type": "section",
                "text": { "type": "mrkdwn", "text": "*Next step:* Customize headers, sections, or footers anytime from Settings." }
            }
        ]
    });
    apply_slack_template(&mut payload, &cfg.slack_template);

    if req.dry_run {
        return Ok(Json(json!({
            "sent": false,
            "dry_run": true,
            "payload": payload,
        })));
    }

    let webhook_url = match audience.as_str() {
        "engineering" => cfg
            .slack_engineering_webhook_url
            .or(cfg.slack_webhook_url),
        _ => cfg.slack_operator_webhook_url.or(cfg.slack_webhook_url),
    }
    .ok_or_else(|| {
        ApiError::BadRequest(format!(
            "no Slack webhook URL configured for '{audience}'; save a webhook URL in Settings first"
        ))
    })?;

    let resp = state
        .webhook_config
        .http_client
        .post(&webhook_url)
        .json(&payload)
        .send()
        .await
        .map_err(|e| {
            // The address holds the webhook's secret, so it is kept out of the message.
            ApiError::BadRequest(format!("Slack webhook request failed: {}", e.without_url()))
        })?;

    if !resp.status().is_success() {
        return Err(ApiError::BadRequest(format!(
            "Slack webhook returned HTTP {}",
            resp.status()
        )));
    }

    Ok(Json(json!({
        "sent": true,
        "audience": audience,
        "payload": payload,
    })))
}

/// Sends a short test message to every configured alert channel and says what each one did,
/// so a person can prove alerts arrive before relying on them. A channel that fails here is
/// listed as a problem; one that works clears its problem.
async fn test_alert_settings(
    State(state): State<AppState>,
    auth: AuthContext,
) -> Result<Json<NotificationOutcome>, ApiError> {
    auth.require_scope(RoleScope::Engineer)?;
    auth.require_hub_wide("or test hub-wide alert settings")?;

    let saved = state.integration_settings().await?;
    let config = state.alert_config_with(&saved);
    let channels =
        deliver_test_alert(&config, Some(&saved.slack_template), INLINE_ALERT_TIMEOUT).await;
    let outcome = NotificationOutcome::from_channels(channels);

    state
        .audit_event(
            &auth.actor,
            auth.department_scope.as_deref(),
            "settings.test_alert_sent",
            "settings",
            "integrations",
            json!({ "notification": outcome }),
        )
        .await?;

    Ok(Json(outcome))
}

#[derive(Debug, Default, Deserialize)]
struct TestLinearRequest {
    #[serde(default)]
    api_key: Option<String>,
}

async fn test_linear_settings(
    State(state): State<AppState>,
    auth: AuthContext,
    Json(req): Json<TestLinearRequest>,
) -> Result<Json<crate::linear::LinearConnectionTest>, ApiError> {
    auth.require_scope(RoleScope::Engineer)?;
    auth.require_hub_wide("or test hub-wide Linear settings")?;
    let cfg = effective_integration_settings(&state).await?;
    let api_key = req
        .api_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or(cfg.linear_api_key.as_deref())
        .ok_or_else(|| {
            ApiError::BadRequest(
                "Linear API key is required; enter your key in Settings first".to_string(),
            )
        })?;

    let result =
        crate::linear::test_linear_connection(&state.webhook_config.http_client, api_key, None)
            .await
            .map_err(|e| ApiError::BadRequest(e.to_string()))?;

    Ok(Json(result))
}

#[derive(Debug, Default, Deserialize)]
struct CreateLinearIssueRequest {
    #[serde(default)]
    team_id: Option<String>,
    #[serde(default)]
    project_id: Option<String>,
}

async fn create_linear_issue_route(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(fingerprint): Path<String>,
    Json(req): Json<CreateLinearIssueRequest>,
) -> Result<Json<crate::linear::LinearCreatedIssue>, ApiError> {
    auth.require_scope(RoleScope::Engineer)?;

    let issue = state
        .store
        .get_issue(&fingerprint)
        .await?
        .ok_or_else(|| ApiError::NotFound(format!("issue '{fingerprint}' not found")))?;
    auth.enforce_department(&issue.department_id)?;

    // An issue a sample run opened stays on this computer: no ticket, by hand either.
    if let Some(latest) = state.store.get_analyzed_run(issue.latest_run_id, None).await? {
        if latest.run.is_sample() {
            return Err(ApiError::Conflict(
                "This issue was opened by a sample run, so no ticket was opened. A ticket is for a failure of a real agent.".to_string(),
            ));
        }
    }

    let cfg = effective_integration_settings(&state).await?;
    let api_key = cfg.linear_api_key.as_deref().ok_or_else(|| {
        ApiError::BadRequest(
            "Linear API key is not configured; connect Linear in Settings first".to_string(),
        )
    })?;
    let team_id = req
        .team_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or(cfg.linear_team_id.as_deref())
        .ok_or_else(|| {
            ApiError::BadRequest(
                "Linear Team ID is required; select a default team in Settings".to_string(),
            )
        })?;
    let project_id = req
        .project_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or(cfg.linear_project_id.as_deref());

    let created = crate::linear::create_linear_issue(
        &state.webhook_config.http_client,
        api_key,
        team_id,
        project_id,
        &issue,
        cfg.dashboard_url
            .as_deref()
            .or(state.webhook_config.link_base_when_unset.as_deref()),
        // The same address the automatic ticket uses, so a test never reaches Linear itself.
        state.webhook_config.linear_endpoint.as_deref(),
    )
    .await
    .map_err(|e| ApiError::BadRequest(e.to_string()))?;

    state
        .audit_event(
            &auth.actor,
            Some(&issue.department_id),
            pipeline::LINEAR_TICKET_CREATED_ACTION,
            "issue",
            &fingerprint,
            json!({
                "linear_id": created.id,
                "linear_identifier": created.identifier,
                "linear_url": created.url,
                "created_for": "dashboard",
            }),
        )
        .await?;

    Ok(Json(created))
}

async fn export_replay_fixture(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(id): Path<Uuid>,
) -> Result<Json<ReplayFixture>, ApiError> {
    auth.require_scope(RoleScope::Engineer)?;

    let analyzed = state
        .store
        .get_analyzed_run(id, auth.department_scope.as_deref())
        .await?
        .ok_or_else(|| ApiError::NotFound(format!("run '{id}' not found")))?;

    let contract = state
        .store
        .get_contract(
            &analyzed.run.identity.department_id,
            &analyzed.run.identity.agent_id,
        )
        .await?;
    let baseline = state
        .store
        .get_baseline_samples(
            &analyzed.run.identity.department_id,
            &analyzed.run.identity.agent_id,
            30,
        )
        .await?;

    Ok(Json(build_replay_fixture(&analyzed, contract, baseline)))
}

async fn propose_contract(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(id): Path<Uuid>,
) -> Result<Json<ContractProposal>, ApiError> {
    auth.require_scope(RoleScope::Engineer)?;

    let analyzed = state
        .store
        .get_analyzed_run(id, auth.department_scope.as_deref())
        .await?
        .ok_or_else(|| ApiError::NotFound(format!("run '{id}' not found")))?;

    let existing = state
        .store
        .get_contract(
            &analyzed.run.identity.department_id,
            &analyzed.run.identity.agent_id,
        )
        .await?;
    let baseline = state
        .store
        .get_baseline_samples(
            &analyzed.run.identity.department_id,
            &analyzed.run.identity.agent_id,
            30,
        )
        .await?;

    Ok(Json(propose_contract_from_failure(
        &analyzed,
        existing.as_ref(),
        &baseline,
    )))
}

#[derive(Debug, Default, Deserialize)]
struct SuppressionQuery {
    department_id: Option<String>,
    agent_id: Option<String>,
}

async fn list_suppressions(
    State(state): State<AppState>,
    auth: AuthContext,
    Query(query): Query<SuppressionQuery>,
) -> Result<Json<Vec<SuppressionRule>>, ApiError> {
    auth.require_scope(RoleScope::Engineer)?;
    let dept = auth
        .department_scope
        .as_deref()
        .or(query.department_id.as_deref());
    let rules = state
        .store
        .list_suppression_rules(dept, query.agent_id.as_deref())
        .await?;
    Ok(Json(rules))
}

async fn delete_suppression(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    auth.require_scope(RoleScope::Engineer)?;
    let deleted = state
        .store
        .delete_suppression_rule(id, auth.department_scope.as_deref())
        .await?;
    if !deleted {
        return Err(ApiError::NotFound(format!(
            "suppression rule '{id}' not found"
        )));
    }
    state
        .audit_event(
            &auth.actor,
            auth.department_scope.as_deref(),
            "suppression.deleted",
            "suppression_rule",
            &id.to_string(),
            json!({}),
        )
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn auto_tune_from_expected_behavior(
    state: &AppState,
    analyzed: &AnalyzedRun,
    feedback: &RunFeedback,
) {
    // Only auto-suppress non-critical Tier-1 findings (never silence Critical findings automatically).
    for finding in &analyzed.tier1.findings {
        if finding.severity == Severity::Critical {
            continue;
        }
        let tool_name = finding
            .span_ids
            .first()
            .and_then(|sid| analyzed.run.spans.iter().find(|s| &s.id == sid))
            .map(|s| s.name.clone());

        let rule = SuppressionRule {
            id: Uuid::new_v4(),
            department_id: analyzed.run.identity.department_id.clone(),
            agent_id: analyzed.run.identity.agent_id.clone(),
            failure_code: finding.code,
            tool_name,
            reason: feedback
                .note
                .clone()
                .unwrap_or_else(|| "Auto-tuned from operator ExpectedBehavior feedback".to_string()),
            created_by: feedback.actor.clone(),
            created_at: Utc::now(),
        };
        match state.store.add_suppression_rule(&rule).await {
            Ok(()) => {
                let _ = state
                    .audit_event(
                        &feedback.actor,
                        Some(&analyzed.run.identity.department_id),
                        "suppression.auto_created",
                        "suppression_rule",
                        &rule.id.to_string(),
                        json!({
                            "agent_id": rule.agent_id,
                            "failure_code": rule.failure_code,
                            "tool_name": rule.tool_name,
                            "source_run_id": analyzed.run.id,
                        }),
                    )
                    .await;
            }
            Err(err) => {
                // The person was told their answer was saved, but the rule that stops this
                // finding from coming back was not, so it must not pass unnoticed.
                tracing::warn!(error = %err, "Failed to save a suppression rule from feedback");
                state.report_problem(ProblemKind::Database, &err.to_string());
            }
        }
    }
}

/// Verifies Slack interactive webhook requests via HMAC-SHA256 (`X-Slack-Signature`)
/// and records `ConfirmFailure`, `ExpectedBehavior`, or `EscalateToEngineering` feedback.
async fn slack_interactive_actions(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Result<Json<serde_json::Value>, ApiError> {
    let persisted = state.integration_settings().await.unwrap_or_default();
    let secret = state
        .slack_signing_secret
        .as_deref()
        .or(persisted.slack_signing_secret.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            ApiError::Unauthorized(
                "Slack interactivity signing secret is not configured (--slack-signing-secret or Settings)"
                    .to_string(),
            )
        })?;

    verify_slack_signature(secret, &headers, &body)?;

    // Slack sends `application/x-www-form-urlencoded` with `payload=<url-encoded JSON>`.
    let body_str = std::str::from_utf8(&body)
        .map_err(|_| ApiError::BadRequest("invalid UTF-8 in Slack action payload".to_string()))?;

    let payload_json_str = if body_str.trim_start().starts_with('{') {
        body_str.to_string()
    } else {
        let mut extracted = None;
        for pair in body_str.split('&') {
            if let Some((k, v)) = pair.split_once('=') {
                if k == "payload" {
                    extracted = Some(percent_decode(v));
                    break;
                }
            }
        }
        extracted.ok_or_else(|| {
            ApiError::BadRequest("missing `payload` form parameter in Slack callback".to_string())
        })?
    };

    let payload: serde_json::Value = serde_json::from_str(&payload_json_str)
        .map_err(|e| ApiError::BadRequest(format!("invalid Slack payload JSON: {e}")))?;

    let action = payload
        .get("actions")
        .and_then(|a| a.as_array())
        .and_then(|arr| arr.first())
        .ok_or_else(|| ApiError::BadRequest("Slack payload missing `actions[0]`".to_string()))?;

    let action_id = action
        .get("action_id")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let run_id_str = action
        .get("value")
        .and_then(|v| v.as_str())
        .ok_or_else(|| ApiError::BadRequest("Slack action missing `value` (run_id)".to_string()))?;
    let run_id = Uuid::parse_str(run_id_str)
        .map_err(|e| ApiError::BadRequest(format!("invalid run_id in Slack action: {e}")))?;

    let kind = match action_id {
        "fm_confirm_failure" | "confirm_failure" => FeedbackKind::ConfirmFailure,
        "fm_expected_behavior" | "expected_behavior" => FeedbackKind::ExpectedBehavior,
        "fm_escalate_engineering" | "escalate_to_engineering" => FeedbackKind::EscalateToEngineering,
        other => {
            return Err(ApiError::BadRequest(format!(
                "unsupported Slack action_id '{other}'"
            )));
        }
    };

    let slack_user = payload
        .get("user")
        .and_then(|u| u.get("username").or_else(|| u.get("name")).or_else(|| u.get("id")))
        .and_then(|v| v.as_str())
        .unwrap_or("slack-user");
    let actor = format!("slack:{}", state.redactor.scrub_str(slack_user).0);

    let feedback = RunFeedback {
        run_id,
        kind: kind.clone(),
        note: Some("Recorded via Slack interactive action".to_string()),
        actor: actor.clone(),
        created_at: Utc::now(),
    };

    // Only the first "Escalate to Engineering" on a run opens an issue and raises an alert.
    let is_escalation = kind == FeedbackKind::EscalateToEngineering;
    let first_escalation = is_escalation
        && !state
            .store
            .list_feedback(run_id, None)
            .await?
            .iter()
            .any(|f| f.kind == FeedbackKind::EscalateToEngineering);

    state.store.add_feedback(&feedback, None).await?;

    let mut reply = format!("Recorded `{:?}` feedback for run `{run_id}`.", kind);

    if let Some(analyzed) = state.store.get_analyzed_run(run_id, None).await? {
        let _ = state
            .audit_event(
                &actor,
                Some(&analyzed.run.identity.department_id),
                "run.feedback_added",
                "run",
                &run_id.to_string(),
                json!({
                    "kind": feedback.kind,
                    "source": "slack_interactive",
                    "actor": actor,
                }),
            )
            .await;

        if kind == FeedbackKind::ExpectedBehavior {
            // A Slack button carries no key, so anyone in the channel can press it. As with
            // an operator key in the dashboard, the note is saved and shown, and nothing
            // stops the pattern from being flagged again.
            reply = "Saved. This does not stop the pattern from being flagged again; an engineer can do that from the run or the Inbox.".to_string();
        }

        if first_escalation {
            pipeline::record_operator_escalation(&state, &analyzed).await;
            let (config, _) = state.effective_alert_config().await;
            reply = if config.has_escalation_channel() {
                "Sent to Engineering. This run is in the Inbox and an alert is on its way. The Inbox shows whether it arrived.".to_string()
            } else {
                "Saved to the Inbox. No engineering alert channel is set up, so nobody else was notified.".to_string()
            };
            // Slack expects an answer within three seconds, so the alert is sent in the
            // background. Its outcome is kept on the note in the Inbox.
            let alert_state = state.clone();
            let alert_feedback = feedback.clone();
            tokio::spawn(async move {
                pipeline::notify_operator_escalation(&alert_state, &analyzed, &alert_feedback)
                    .await;
            });
        } else if is_escalation {
            reply = "Note added to the Inbox. An alert goes out only for the first note on a run, so no new alert was sent.".to_string();
        }
    }

    Ok(Json(json!({
        "response_type": "ephemeral",
        "replace_original": false,
        "text": reply,
    })))
}

fn verify_slack_signature(
    signing_secret: &str,
    headers: &HeaderMap,
    raw_body: &[u8],
) -> Result<(), ApiError> {
    use hmac::{Hmac, Mac};
    use sha2::Sha256;

    let ts_str = headers
        .get("x-slack-request-timestamp")
        .and_then(|v| v.to_str().ok())
        .ok_or_else(|| ApiError::Unauthorized("missing X-Slack-Request-Timestamp".to_string()))?;
    let sig_header = headers
        .get("x-slack-signature")
        .and_then(|v| v.to_str().ok())
        .ok_or_else(|| ApiError::Unauthorized("missing X-Slack-Signature".to_string()))?;

    let ts: i64 = ts_str
        .trim()
        .parse()
        .map_err(|_| ApiError::Unauthorized("invalid X-Slack-Request-Timestamp".to_string()))?;
    let now = Utc::now().timestamp();
    if (now - ts).abs() > 300 {
        return Err(ApiError::Unauthorized(
            "Slack request timestamp outside 5-minute replay window".to_string(),
        ));
    }

    let provided_hex = sig_header
        .strip_prefix("v0=")
        .ok_or_else(|| ApiError::Unauthorized("invalid X-Slack-Signature format".to_string()))?;
    let provided_bytes = hex::decode(provided_hex)
        .map_err(|_| ApiError::Unauthorized("invalid hex in X-Slack-Signature".to_string()))?;

    let mut mac = Hmac::<Sha256>::new_from_slice(signing_secret.as_bytes())
        .map_err(|_| ApiError::Internal("failed to initialize Slack HMAC".to_string()))?;
    mac.update(b"v0:");
    mac.update(ts_str.as_bytes());
    mac.update(b":");
    mac.update(raw_body);

    mac.verify_slice(&provided_bytes)
        .map_err(|_| ApiError::Unauthorized("invalid X-Slack-Signature".to_string()))
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                if let Ok(hex_str) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                    if let Ok(val) = u8::from_str_radix(hex_str, 16) {
                        out.push(val);
                        i += 3;
                        continue;
                    }
                }
                out.push(bytes[i]);
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Prometheus text exposition endpoint (`GET /metrics`) for fleet & daemon monitoring.
///
/// A local companion accepts this without a key. A hub (`require_auth`) requires an
/// engineer or admin key, the same bar as the rest of the fleet API. Caddy hiding the
/// path is not a substitute: a bare binary and a Kubernetes pod still listen on it.
async fn prometheus_metrics(
    State(state): State<AppState>,
    auth: AuthContext,
) -> Result<Response, ApiError> {
    auth.require_scope(RoleScope::Engineer)?;
    // A key limited to one department gets that department's figures only, and none of the
    // figures that cover the whole hub (database size, outbox, ingest queue).
    let department = auth.department_scope.as_deref();
    let fleet = state.store.get_fleet_summary(department).await?;
    let open_issues = state
        .store
        .list_issues(department)
        .await?
        .into_iter()
        .filter(|i| i.status == IssueStatus::Open)
        .count();
    let run_figures = format!(
        "# HELP failuremode_runs_total Total analyzed runs by verdict status\n\
         # TYPE failuremode_runs_total counter\n\
         failuremode_runs_total{{verdict=\"healthy\"}} {}\n\
         failuremode_runs_total{{verdict=\"caveat\"}} {}\n\
         failuremode_runs_total{{verdict=\"silent_failure\"}} {}\n\
         # HELP failuremode_secrets_scrubbed_total Total secrets redacted across runs\n\
         # TYPE failuremode_secrets_scrubbed_total counter\n\
         failuremode_secrets_scrubbed_total {}\n\
         # HELP failuremode_tracked_issues_open Current open deduplicated silent-failure issues\n\
         # TYPE failuremode_tracked_issues_open gauge\n\
         failuremode_tracked_issues_open {}\n",
        fleet.healthy_runs,
        fleet.caveat_runs,
        fleet.silent_failure_runs,
        fleet.total_secrets_scrubbed,
        open_issues,
    );
    if department.is_some() {
        return Ok((
            [(
                header::CONTENT_TYPE,
                HeaderValue::from_static("text/plain; version=0.0.4; charset=utf-8"),
            )],
            run_figures,
        )
            .into_response());
    }
    let storage = state.store.storage_stats().await?;
    let queue = state.ingest_queue.stats().await;

    let body = run_figures + &format!(
        "# HELP failuremode_storage_db_bytes Current SQLite database size in bytes\n\
         # TYPE failuremode_storage_db_bytes gauge\n\
         failuremode_storage_db_bytes {}\n\
         # HELP failuremode_storage_pending_outbox Unsynced outbox items queued for Hub sync\n\
         # TYPE failuremode_storage_pending_outbox gauge\n\
         failuremode_storage_pending_outbox {}\n\
         # HELP failuremode_ingest_queue_depth Current items queued in bounded background ingest\n\
         # TYPE failuremode_ingest_queue_depth gauge\n\
         failuremode_ingest_queue_depth {}\n\
         # HELP failuremode_ingest_queue_dropped_oldest_total Items evicted by drop-oldest backpressure\n\
         # TYPE failuremode_ingest_queue_dropped_oldest_total counter\n\
         failuremode_ingest_queue_dropped_oldest_total {}\n",
        storage.db_size_bytes,
        storage.pending_outbox_count,
        queue.queue_depth,
        queue.dropped_oldest,
    );

    Ok((
        [(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/plain; version=0.0.4; charset=utf-8"),
        )],
        body,
    )
        .into_response())
}

#[derive(Debug, Default, Deserialize)]
struct AuditQuery {
    limit: Option<u32>,
    department_id: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct AuditListResponse {
    pub events: Vec<AuditEvent>,
    pub chain_valid: bool,
}

async fn list_audit(
    State(state): State<AppState>,
    auth: AuthContext,
    Query(query): Query<AuditQuery>,
) -> Result<Json<AuditListResponse>, ApiError> {
    auth.require_scope(RoleScope::Engineer)?;

    let limit = query.limit.unwrap_or(100).min(1000);
    let dept = auth
        .department_scope
        .as_deref()
        .or(query.department_id.as_deref());

    let events = state.store.list_audit_events(dept, limit).await?;
    let chain_valid = match state.store.verify_audit_chain().await {
        Ok(valid) => valid,
        Err(StoreError::AuditIntegrity(reason)) => {
            tracing::error!(error = %reason, "Audit hash chain verification failed");
            false
        }
        Err(err) => return Err(err.into()),
    };

    Ok(Json(AuditListResponse {
        events,
        chain_valid,
    }))
}

#[derive(Debug, Deserialize)]
pub struct CreateApiKeyRequest {
    pub name: String,
    #[serde(default)]
    pub department_id: Option<String>,
    pub scopes: Vec<RoleScope>,
}

/// API key metadata safe to show in the dashboard. The hash never leaves the server.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiKeyView {
    pub id: Uuid,
    pub name: String,
    pub department_id: Option<String>,
    pub scopes: Vec<RoleScope>,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub revoked_at: Option<chrono::DateTime<chrono::Utc>>,
}

impl From<ApiKeyRecord> for ApiKeyView {
    fn from(record: ApiKeyRecord) -> Self {
        Self {
            id: record.id,
            name: record.name,
            department_id: record.department_id,
            scopes: record.scopes,
            created_at: record.created_at,
            revoked_at: record.revoked_at,
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct CreateApiKeyResponse {
    pub record: ApiKeyView,
    pub plaintext_key: String,
}

async fn create_key(
    State(state): State<AppState>,
    auth: AuthContext,
    Json(req): Json<CreateApiKeyRequest>,
) -> Result<(StatusCode, Json<CreateApiKeyResponse>), ApiError> {
    auth.require_scope(RoleScope::Admin)?;

    let name = req.name.trim();
    if name.is_empty() {
        return Err(ApiError::BadRequest(
            "API key name must not be empty".to_string(),
        ));
    }
    if req.scopes.is_empty() {
        return Err(ApiError::BadRequest(
            "API key must specify at least one scope".to_string(),
        ));
    }

    let department_id = req
        .department_id
        .map(|d| d.trim().to_string())
        .filter(|d| !d.is_empty());

    // Prevent a department-scoped admin key from minting unscoped or cross-tenant keys.
    if let Some(scoped) = &auth.department_scope {
        if department_id.as_deref() != Some(scoped.as_str()) {
            return Err(ApiError::Forbidden(format!(
                "department-scoped admin key can only create keys for department '{scoped}'"
            )));
        }
    }

    let plaintext_key = format!("fm_live_{}", Uuid::new_v4().simple());
    let key_hash = hash_api_key(&plaintext_key);

    let record = ApiKeyRecord {
        id: Uuid::new_v4(),
        name: name.to_string(),
        key_hash,
        department_id: department_id.clone(),
        scopes: req.scopes,
        created_at: Utc::now(),
        revoked_at: None,
    };

    state.store.create_api_key(&record).await?;

    state
        .audit_event(
            &auth.actor,
            record.department_id.as_deref(),
            "api_key.created",
            "api_key",
            &record.id.to_string(),
            json!({
                "name": record.name,
                "department_id": record.department_id,
                "scopes": record.scopes,
            }),
        )
        .await?;

    Ok((
        StatusCode::CREATED,
        Json(CreateApiKeyResponse {
            record: record.into(),
            plaintext_key,
        }),
    ))
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ListApiKeysResponse {
    pub keys: Vec<ApiKeyView>,
}

async fn list_keys(
    State(state): State<AppState>,
    auth: AuthContext,
    Query(query): Query<DepartmentQuery>,
) -> Result<Json<ListApiKeysResponse>, ApiError> {
    auth.require_scope(RoleScope::Admin)?;

    let dept = auth
        .department_scope
        .as_deref()
        .or(query.department_id.as_deref());
    let keys = state.store.list_api_keys(dept).await?;
    Ok(Json(ListApiKeysResponse {
        keys: keys.into_iter().map(ApiKeyView::from).collect(),
    }))
}

#[derive(Debug, Serialize, Deserialize)]
pub struct RevokeApiKeyResponse {
    pub revoked: bool,
    pub id: Uuid,
}

async fn revoke_key(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(id): Path<Uuid>,
) -> Result<Json<RevokeApiKeyResponse>, ApiError> {
    auth.require_scope(RoleScope::Admin)?;

    if let Some(scoped) = &auth.department_scope {
        let dept_keys = state.store.list_api_keys(Some(scoped)).await?;
        if !dept_keys.iter().any(|k| k.id == id) {
            return Err(ApiError::NotFound(format!("api key {id} not found")));
        }
    }

    state.store.revoke_api_key(id).await?;

    state
        .audit_event(
            &auth.actor,
            auth.department_scope.as_deref(),
            "api_key.revoked",
            "api_key",
            &id.to_string(),
            json!({
                "key_id": id,
            }),
        )
        .await?;

    Ok(Json(RevokeApiKeyResponse { revoked: true, id }))
}

fn text_response(body: String, content_type: &'static str) -> Response {
    ([(header::CONTENT_TYPE, content_type)], body).into_response()
}

fn scrub_str_into(
    redactor: &fm_redact::Redactor,
    text: &mut String,
    summary: &mut RedactionSummary,
) {
    let (clean, s) = redactor.scrub_str(text);
    if s.secrets_scrubbed > 0 {
        summary.merge(s);
        *text = clean;
    }
}

fn scrub_json_into(
    redactor: &fm_redact::Redactor,
    value: &mut serde_json::Value,
    summary: &mut RedactionSummary,
) {
    let (clean, s) = redactor.scrub_json(value);
    if s.secrets_scrubbed > 0 {
        summary.merge(s);
        *value = clean;
    }
}

/// Defense-in-depth Hub scrubbing for all persisted text & JSON fields inside synced reports,
/// Tier-1 findings, and Tier-2 critic verdicts.
fn scrub_synced_analysis(
    redactor: &fm_redact::Redactor,
    tier1: &mut fm_core::Tier1Result,
    critic: &mut Option<fm_core::CriticVerdict>,
    report: &mut fm_core::RunReport,
    summary: &mut RedactionSummary,
) {
    for finding in &mut tier1.findings {
        scrub_str_into(redactor, &mut finding.message, summary);
        scrub_json_into(redactor, &mut finding.evidence, summary);
    }

    if let Some(c) = critic.as_mut() {
        scrub_str_into(redactor, &mut c.operator_summary, summary);
        scrub_str_into(redactor, &mut c.engineering_diagnosis, summary);
    }

    scrub_str_into(redactor, &mut report.operator.badge, summary);
    scrub_str_into(redactor, &mut report.operator.what_happened, summary);
    scrub_str_into(redactor, &mut report.operator.impact, summary);
    scrub_str_into(redactor, &mut report.operator.next_step, summary);

    scrub_str_into(redactor, &mut report.engineering.evidence_summary, summary);
    for finding in &mut report.engineering.tier1_findings {
        scrub_str_into(redactor, &mut finding.message, summary);
        scrub_json_into(redactor, &mut finding.evidence, summary);
    }
    if let Some(c) = report.engineering.critic.as_mut() {
        scrub_str_into(redactor, &mut c.operator_summary, summary);
        scrub_str_into(redactor, &mut c.engineering_diagnosis, summary);
    }
}
