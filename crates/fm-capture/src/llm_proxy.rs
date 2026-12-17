use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::Arc;

use anyhow::{Context, Result};
use axum::body::{Body, Bytes};
use axum::extract::{Request, State};
use axum::http::{header, HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Router;
use chrono::{DateTime, Utc};
use fm_core::{
    RunStatus, Span, SpanError, SpanKind, SpanStatus, UnredactedRun, OUTPUT_COUNT_FROM_LAST_TOOL_RESULT,
    OUTPUT_COUNT_SOURCE_ATTR,
};
use futures_util::StreamExt;
use serde_json::{Map, Value};
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use uuid::Uuid;

use crate::emitter::{inspect_tool_payload, CaptureConfig, CaptureEmitter};

/// Maximum tapped response bytes kept in memory for passive post-stream parsing (2 MiB).
const MAX_TAPPED_BYTES: usize = 2 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpstreamProvider {
    Auto,
    Xai,
    Anthropic,
    OpenAi,
}

impl UpstreamProvider {
    /// Parses a `--provider` value. An unrecognised name is an error rather than a silent
    /// fallback, so a typo can never send one vendor's key to another vendor.
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "" | "auto" => Ok(Self::Auto),
            "xai" | "grok" => Ok(Self::Xai),
            "anthropic" | "claude" => Ok(Self::Anthropic),
            "openai" => Ok(Self::OpenAi),
            other => Err(format!(
                "unknown --provider '{other}'; expected one of: auto, xai, anthropic, openai (or pass --upstream <url>)"
            )),
        }
    }

    pub fn default_base_url(self) -> &'static str {
        match self {
            Self::Xai => "https://api.x.ai",
            Self::Anthropic => "https://api.anthropic.com",
            Self::OpenAi | Self::Auto => "https://api.openai.com",
        }
    }
}

#[derive(Debug, Clone)]
pub struct ProxyConfig {
    pub provider: UpstreamProvider,
    /// Optional explicit upstream URL (overrides provider auto-detection; great for VPC/tests).
    pub upstream_url: Option<String>,
    pub capture: CaptureConfig,
    /// Opt-in bounded exponential-backoff retries on transient upstream HTTP 429/502/503/504 (`0` = disabled).
    pub self_heal_retries: u32,
}

#[derive(Clone)]
struct ProxyState {
    config: Arc<ProxyConfig>,
    upstream_client: reqwest::Client,
    emitter: CaptureEmitter,
}

/// Builds an Axum router implementing a streaming, fail-open LLM reverse proxy for
/// `XAI_BASE_URL`, `ANTHROPIC_BASE_URL`, `OPENAI_BASE_URL`, or a custom `--upstream` URL.
pub fn build_proxy_router(config: ProxyConfig) -> Router {
    let emitter = CaptureEmitter::new(config.capture.clone());
    let upstream_client = reqwest::Client::builder()
        .pool_idle_timeout(std::time::Duration::from_secs(90))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());

    let state = ProxyState {
        config: Arc::new(config),
        upstream_client,
        emitter,
    };

    Router::new()
        .fallback(handle_proxy_request)
        .with_state(state)
}

/// Starts the standalone streaming LLM reverse proxy listener (`failuremode proxy`).
pub async fn run_llm_proxy(host: &str, port: u16, config: ProxyConfig) -> Result<SocketAddr> {
    let bind_addr = format!("{host}:{port}");
    let listener = TcpListener::bind(&bind_addr)
        .await
        .with_context(|| format!("failed to bind FailureMode LLM proxy on '{bind_addr}'"))?;
    let local_addr = listener.local_addr()?;

    tracing::info!(
        listen = %format!("http://{local_addr}"),
        provider = ?config.provider,
        upstream = config.upstream_url.as_deref().unwrap_or("auto"),
        failuremode_server = %config.capture.server_url,
        "FailureMode fail-open LLM reverse proxy started"
    );

    let router = build_proxy_router(config);
    axum::serve(listener, router)
        .await
        .context("LLM proxy server terminated with error")?;
    Ok(local_addr)
}

/// Picks the upstream a request is forwarded to.
///
/// In `auto` mode a request is forwarded only when it positively identifies its vendor: the
/// Anthropic path or headers, or the vendor prefix of the bearer key. Anything else is refused,
/// because guessing would hand the caller's key and prompt to the wrong company.
pub fn resolve_upstream_base(
    config: &ProxyConfig,
    path: &str,
    headers: &HeaderMap,
) -> Result<String, String> {
    if let Some(explicit) = config
        .upstream_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Ok(explicit.trim_end_matches('/').to_string());
    }

    let provider = match config.provider {
        UpstreamProvider::Auto => detect_provider(path, headers).ok_or_else(|| {
            "FailureMode proxy could not tell which provider this request is for, so it was not forwarded. Start the proxy with --provider xai|anthropic|openai, or with --upstream <url>."
                .to_string()
        })?,
        other => other,
    };
    Ok(provider.default_base_url().to_string())
}

fn detect_provider(path: &str, headers: &HeaderMap) -> Option<UpstreamProvider> {
    if path.starts_with("/v1/messages")
        || headers.contains_key("anthropic-version")
        || headers.contains_key("x-api-key")
    {
        return Some(UpstreamProvider::Anthropic);
    }

    let bearer = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().split_once(char::is_whitespace))
        .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("bearer"))
        .map(|(_, token)| token.trim())?;

    if bearer.starts_with("xai-") {
        Some(UpstreamProvider::Xai)
    } else if bearer.starts_with("sk-ant-") {
        Some(UpstreamProvider::Anthropic)
    } else if bearer.starts_with("sk-") {
        Some(UpstreamProvider::OpenAi)
    } else {
        None
    }
}

async fn handle_proxy_request(State(state): State<ProxyState>, req: Request) -> Response {
    let started_at = Utc::now();
    let method = req.method().clone();
    let uri = req.uri().clone();
    let path_and_query = uri
        .path_and_query()
        .map(|pq| pq.as_str().to_string())
        .unwrap_or_else(|| "/".to_string());
    let path = uri.path().to_string();
    let req_headers = req.headers().clone();

    let upstream_base = match resolve_upstream_base(&state.config, &path, &req_headers) {
        Ok(base) => base,
        Err(message) => return (StatusCode::BAD_GATEWAY, message).into_response(),
    };
    let target_url = format!("{upstream_base}{path_and_query}");

    let req_bytes = match axum::body::to_bytes(req.into_body(), 16 * 1024 * 1024).await {
        Ok(b) => b,
        Err(err) => {
            return (
                StatusCode::BAD_REQUEST,
                format!("failed to read request body: {err}"),
            )
                .into_response();
        }
    };

    let req_method = reqwest::Method::from_bytes(method.as_str().as_bytes())
        .unwrap_or(reqwest::Method::POST);

    let max_retries = state.config.self_heal_retries.min(3);
    let mut attempt: u32 = 0;
    let mut upstream_result;

    loop {
        let mut outbound = state
            .upstream_client
            .request(req_method.clone(), &target_url);

        for (name, value) in &req_headers {
            if is_hop_by_hop(name) || name == header::HOST || name == header::CONTENT_LENGTH {
                continue;
            }
            if let Ok(rname) = reqwest::header::HeaderName::from_bytes(name.as_str().as_bytes()) {
                if let Ok(rval) = reqwest::header::HeaderValue::from_bytes(value.as_bytes()) {
                    outbound = outbound.header(rname, rval);
                }
            }
        }

        if !req_bytes.is_empty() {
            outbound = outbound.body(req_bytes.clone());
        }

        upstream_result = outbound.send().await;

        let should_retry = match &upstream_result {
            Ok(resp) => matches!(resp.status().as_u16(), 429 | 502 | 503 | 504),
            Err(_) => true,
        };
        if !should_retry || attempt >= max_retries {
            break;
        }
        attempt += 1;
        let backoff_ms = (150u64 << (attempt - 1)).min(1000);
        tokio::time::sleep(std::time::Duration::from_millis(backoff_ms)).await;
    }

    let upstream_resp = match upstream_result {
        Ok(resp) => resp,
        Err(err) => {
            let err_msg = err.to_string();
            let err_for_task = err_msg.clone();
            // Even when upstream fails, emit a redacted run capturing the upstream network error.
            let emitter = state.emitter.clone();
            let req_clone = req_bytes.clone();
            let path_clone = path.clone();
            tokio::spawn(async move {
                if let Some(run) = build_proxy_run(
                    emitter.config(),
                    &path_clone,
                    &req_clone,
                    502,
                    false,
                    serde_json::json!({ "error": err_for_task }).to_string().as_bytes(),
                    started_at,
                    Utc::now(),
                ) {
                    let _ = emitter.emit_fail_open(run).await;
                }
            });
            return (
                StatusCode::BAD_GATEWAY,
                format!("upstream request failed: {err_msg}"),
            )
                .into_response();
        }
    };

    let status_u16 = upstream_resp.status().as_u16();
    let status = StatusCode::from_u16(status_u16).unwrap_or(StatusCode::BAD_GATEWAY);
    let content_type = upstream_resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    let is_sse = content_type.contains("text/event-stream");

    let mut resp_builder = Response::builder().status(status);
    for (name, value) in upstream_resp.headers() {
        if let Ok(hname) = HeaderName::from_bytes(name.as_str().as_bytes()) {
            if is_hop_by_hop(&hname) || (is_sse && hname == header::CONTENT_LENGTH) {
                continue;
            }
            if let Ok(hval) = HeaderValue::from_bytes(value.as_bytes()) {
                resp_builder = resp_builder.header(hname, hval);
            }
        }
    }

    let emitter = state.emitter.clone();

    if is_sse {
        // True zero-blocking streaming passthrough: forward every chunk immediately via mpsc
        // while keeping a bounded copy for passive background parsing after stream completion.
        let (tx, rx) = mpsc::channel::<Result<Bytes, Infallible>>(32);
        let mut byte_stream = upstream_resp.bytes_stream();

        tokio::spawn(async move {
            let mut tapped = Vec::new();
            while let Some(chunk_res) = byte_stream.next().await {
                match chunk_res {
                    Ok(chunk) => {
                        if tapped.len() < MAX_TAPPED_BYTES {
                            let remaining = MAX_TAPPED_BYTES - tapped.len();
                            tapped.extend_from_slice(&chunk[..chunk.len().min(remaining)]);
                        }
                        if tx.send(Ok(chunk)).await.is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
            drop(tx);
            // A stream longer than the cap was cut mid-frame. Keep whole lines only, so no
            // half of a frame (and no half of a secret in it) reaches the scrubber or the store.
            if tapped.len() >= MAX_TAPPED_BYTES {
                let keep = tapped.iter().rposition(|b| *b == b'\n').map_or(0, |at| at + 1);
                tapped.truncate(keep);
            }

            let ended_at = Utc::now();
            if let Some(run) = build_proxy_run(
                emitter.config(),
                &path,
                &req_bytes,
                status_u16,
                true,
                &tapped,
                started_at,
                ended_at,
            ) {
                let _ = emitter.emit_fail_open(run).await;
            }
        });

        let stream = futures_util::stream::unfold(rx, |mut rx| async move {
            rx.recv().await.map(|item| (item, rx))
        });

        return resp_builder
            .body(Body::from_stream(stream))
            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
    }

    // Non-streaming response: forward exact bytes immediately, parse & emit in background.
    let resp_bytes = match upstream_resp.bytes().await {
        Ok(b) => b,
        Err(err) => {
            return (
                StatusCode::BAD_GATEWAY,
                format!("failed reading upstream response: {err}"),
            )
                .into_response();
        }
    };

    let ended_at = Utc::now();
    let tapped_resp = resp_bytes.clone();
    let self_heal_attempts = attempt;
    tokio::spawn(async move {
        if let Some(mut run) = build_proxy_run(
            emitter.config(),
            &path,
            &req_bytes,
            status_u16,
            false,
            &tapped_resp,
            started_at,
            ended_at,
        ) {
            if self_heal_attempts > 0 {
                run.attributes.insert(
                    "proxy.self_healed".to_string(),
                    Value::Bool(status_u16 < 400),
                );
                run.attributes.insert(
                    "proxy.self_heal_attempts".to_string(),
                    Value::from(self_heal_attempts),
                );
            }
            let _ = emitter.emit_fail_open(run).await;
        }
    });

    resp_builder
        .body(Body::from(resp_bytes))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

fn is_hop_by_hop(name: &HeaderName) -> bool {
    matches!(
        name.as_str().to_ascii_lowercase().as_str(),
        "connection"
            | "keep-alive"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "te"
            | "trailers"
            | "transfer-encoding"
            | "upgrade"
    )
}

/// Passively parses an intercepted LLM HTTP exchange (OpenAI/xAI or Anthropic, JSON or SSE)
/// into an `UnredactedRun` with LLM + tool spans ready for capture-edge redaction.
#[allow(clippy::too_many_arguments)]
pub fn build_proxy_run(
    config: &CaptureConfig,
    path: &str,
    req_bytes: &[u8],
    http_status: u16,
    is_sse: bool,
    resp_bytes: &[u8],
    started_at: DateTime<Utc>,
    ended_at: DateTime<Utc>,
) -> Option<UnredactedRun> {
    let req_json: Value = serde_json::from_slice(req_bytes).unwrap_or(Value::Null);
    let mut model = req_json
        .get("model")
        .and_then(Value::as_str)
        .map(str::to_string);

    let mut spans = Vec::new();
    let llm_span_id = Uuid::new_v4().simple().to_string();

    // 1. Extract any prior tool_result messages embedded in the request conversation history
    //    (OpenAI `role: "tool"` and Anthropic `type: "tool_result"`), because swallowed tool
    //    errors & pagination cutoffs often show up right here before the model summarizes them!
    let mut last_tool_item_count: Option<u64> = None;
    if let Some(messages) = req_json.get("messages").and_then(Value::as_array) {
        for msg in messages {
            // OpenAI / xAI tool message format
            if msg.get("role").and_then(Value::as_str) == Some("tool") {
                let tool_name = msg
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("tool_call")
                    .to_string();
                let content = msg.get("content").cloned().unwrap_or(Value::Null);
                let (span, count) = build_tool_result_span(
                    &llm_span_id,
                    &tool_name,
                    content,
                    false,
                    started_at,
                );
                if count.is_some() {
                    last_tool_item_count = count;
                }
                spans.push(span);
            }

            // Anthropic `content: [{ type: "tool_result", ... }]` format
            if let Some(blocks) = msg.get("content").and_then(Value::as_array) {
                for block in blocks {
                    if block.get("type").and_then(Value::as_str) == Some("tool_result") {
                        let tool_name = block
                            .get("tool_use_id")
                            .and_then(Value::as_str)
                            .unwrap_or("anthropic_tool")
                            .to_string();
                        let is_error = block
                            .get("is_error")
                            .and_then(Value::as_bool)
                            .unwrap_or(false);
                        let content = block.get("content").cloned().unwrap_or(Value::Null);
                        let (span, count) = build_tool_result_span(
                            &llm_span_id,
                            &tool_name,
                            content,
                            is_error,
                            started_at,
                        );
                        if count.is_some() {
                            last_tool_item_count = count;
                        }
                        spans.push(span);
                    }
                }
            }
        }
    }

    // 2. Parse response (JSON or SSE) for model, tokens, assistant output, and tool_calls.
    let parsed_resp = if is_sse {
        parse_sse_response(resp_bytes)
    } else {
        parse_json_response(resp_bytes)
    };

    if let Some(resp_model) = parsed_resp.model {
        model = Some(resp_model);
    }

    let mut llm_attrs = Map::new();
    llm_attrs.insert("capture.source".to_string(), Value::String("llm_proxy".to_string()));
    llm_attrs.insert("http.route".to_string(), Value::String(path.to_string()));
    llm_attrs.insert(
        "http.response.status_code".to_string(),
        Value::from(http_status),
    );
    if let Some(ref m) = model {
        llm_attrs.insert("gen_ai.response.model".to_string(), Value::String(m.clone()));
    }
    if let Some(tokens) = parsed_resp.token_count {
        llm_attrs.insert("failuremode.token_count".to_string(), Value::from(tokens));
    }

    let is_http_err = http_status >= 400;
    let llm_span = Span {
        id: llm_span_id.clone(),
        parent_id: None,
        name: format!("llm.proxy.{path}"),
        kind: SpanKind::Llm,
        started_at,
        ended_at,
        status: if is_http_err {
            SpanStatus::Error
        } else {
            SpanStatus::Ok
        },
        input: Some(req_json),
        output: Some(parsed_resp.output.clone()),
        attributes: llm_attrs,
        error: is_http_err.then(|| SpanError {
            message: format!("Upstream LLM returned HTTP {http_status}"),
            code: Some(format!("http_{http_status}")),
            http_status: Some(http_status),
        }),
    };

    // Place LLM root span first, followed by tool spans.
    let mut all_spans = Vec::with_capacity(1 + spans.len() + parsed_resp.tool_calls.len());
    all_spans.push(llm_span);
    all_spans.extend(spans);

    for (tool_name, args) in parsed_resp.tool_calls {
        let mut attrs = Map::new();
        attrs.insert("gen_ai.tool.name".to_string(), Value::String(tool_name.clone()));
        attrs.insert("capture.source".to_string(), Value::String("llm_proxy".to_string()));
        all_spans.push(Span {
            id: Uuid::new_v4().simple().to_string(),
            parent_id: Some(llm_span_id.clone()),
            name: format!("tool.{tool_name}"),
            kind: SpanKind::Tool,
            started_at: ended_at,
            ended_at,
            status: SpanStatus::Ok,
            input: Some(args),
            output: None,
            attributes: attrs,
            error: None,
        });
    }

    let mut run_attrs = Map::new();
    run_attrs.insert("capture.adapter".to_string(), Value::String("llm_proxy".to_string()));
    run_attrs.insert("proxy.is_sse".to_string(), Value::Bool(is_sse));
    if last_tool_item_count.is_some() {
        run_attrs.insert(
            OUTPUT_COUNT_SOURCE_ATTR.to_string(),
            Value::String(OUTPUT_COUNT_FROM_LAST_TOOL_RESULT.to_string()),
        );
    }

    Some(UnredactedRun {
        id: Uuid::new_v4(),
        identity: config.build_identity(model),
        started_at,
        ended_at,
        status: RunStatus::Ok,
        spans: all_spans,
        final_output: parsed_resp.output,
        output_item_count: last_tool_item_count,
        token_count: parsed_resp.token_count,
        mission_override: None,
        attributes: run_attrs,
    })
}

fn build_tool_result_span(
    parent_id: &str,
    tool_name: &str,
    content: Value,
    is_error_flag: bool,
    timestamp: DateTime<Utc>,
) -> (Span, Option<u64>) {
    let mut attrs = Map::new();
    attrs.insert("capture.source".to_string(), Value::String("llm_proxy".to_string()));
    attrs.insert("gen_ai.tool.name".to_string(), Value::String(tool_name.to_string()));

    let (http_status, count) = inspect_tool_payload(&content, &mut attrs);
    let is_http_err = http_status.map(|c| c >= 400).unwrap_or(false);
    let is_err = is_error_flag || is_http_err;

    let span = Span {
        id: Uuid::new_v4().simple().to_string(),
        parent_id: Some(parent_id.to_string()),
        name: format!("tool.{tool_name}"),
        kind: SpanKind::Tool,
        started_at: timestamp,
        ended_at: timestamp,
        status: if is_err {
            SpanStatus::Error
        } else {
            SpanStatus::Ok
        },
        input: None,
        output: Some(content),
        attributes: attrs,
        error: is_err.then(|| SpanError {
            message: if let Some(code) = http_status.filter(|&c| c >= 400) {
                format!("Tool result contained HTTP {code}")
            } else {
                "Tool result marked as error".to_string()
            },
            code: is_error_flag.then(|| "tool_result_error".to_string()),
            http_status,
        }),
    };

    (span, count)
}

#[derive(Default)]
struct ParsedLlmResponse {
    model: Option<String>,
    token_count: Option<u64>,
    output: Value,
    tool_calls: Vec<(String, Value)>,
}

/// How much of a reply that is not JSON is kept as the model's output.
const NON_JSON_BODY_CHARS: usize = 1024;

fn parse_json_response(bytes: &[u8]) -> ParsedLlmResponse {
    let Ok(val) = serde_json::from_slice::<Value>(bytes) else {
        return ParsedLlmResponse {
            output: Value::String(crate::emitter::scrub_then_truncate(
                &String::from_utf8_lossy(bytes),
                NON_JSON_BODY_CHARS,
            )),
            ..Default::default()
        };
    };

    let model = val
        .get("model")
        .and_then(Value::as_str)
        .map(str::to_string);

    let token_count = val.get("usage").and_then(|u| {
        u.get("total_tokens").and_then(Value::as_u64).or_else(|| {
            let input = u
                .get("input_tokens")
                .or_else(|| u.get("prompt_tokens"))
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let output = u
                .get("output_tokens")
                .or_else(|| u.get("completion_tokens"))
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let sum = input.saturating_add(output);
            (sum > 0).then_some(sum)
        })
    });

    let mut tool_calls = Vec::new();
    let mut output = Value::Null;

    // OpenAI / xAI chat completions format
    if let Some(choice0) = val
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
    {
        if let Some(msg) = choice0.get("message") {
            if let Some(content) = msg.get("content") {
                if !content.is_null() {
                    output = content.clone();
                }
            }
            if let Some(tcs) = msg.get("tool_calls").and_then(Value::as_array) {
                for tc in tcs {
                    if let Some(func) = tc.get("function") {
                        let name = func
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or("tool")
                            .to_string();
                        let args = func
                            .get("arguments")
                            .and_then(Value::as_str)
                            .and_then(|s| serde_json::from_str::<Value>(s).ok())
                            .or_else(|| func.get("arguments").cloned())
                            .unwrap_or(Value::Null);
                        tool_calls.push((name, args));
                    }
                }
            }
        }
    } else if let Some(blocks) = val.get("content").and_then(Value::as_array) {
        // Anthropic `/v1/messages` format
        let mut texts = Vec::new();
        for block in blocks {
            match block.get("type").and_then(Value::as_str) {
                Some("text") => {
                    if let Some(t) = block.get("text").and_then(Value::as_str) {
                        texts.push(t);
                    }
                }
                Some("tool_use") => {
                    let name = block
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("tool")
                        .to_string();
                    let args = block.get("input").cloned().unwrap_or(Value::Null);
                    tool_calls.push((name, args));
                }
                _ => {}
            }
        }
        if !texts.is_empty() {
            output = Value::String(texts.join("\n"));
        }
    }

    if output.is_null() {
        output = val;
    }

    ParsedLlmResponse {
        model,
        token_count,
        output,
        tool_calls,
    }
}

fn parse_sse_response(bytes: &[u8]) -> ParsedLlmResponse {
    let text = String::from_utf8_lossy(bytes);
    let mut model: Option<String> = None;
    let mut token_count: Option<u64> = None;
    let mut assembled_text = String::new();

    for line in text.lines() {
        let Some(data) = line.strip_prefix("data:").map(str::trim) else {
            continue;
        };
        if data.is_empty() || data == "[DONE]" {
            continue;
        }
        let Ok(chunk) = serde_json::from_str::<Value>(data) else {
            continue;
        };

        if model.is_none() {
            model = chunk
                .get("model")
                .or_else(|| chunk.get("message").and_then(|m| m.get("model")))
                .and_then(Value::as_str)
                .map(str::to_string);
        }

        // OpenAI / xAI SSE delta
        if let Some(delta_text) = chunk
            .get("choices")
            .and_then(Value::as_array)
            .and_then(|a| a.first())
            .and_then(|c| c.get("delta"))
            .and_then(|d| d.get("content"))
            .and_then(Value::as_str)
        {
            assembled_text.push_str(delta_text);
        }

        // Anthropic SSE delta
        if let Some(delta_text) = chunk
            .get("delta")
            .and_then(|d| d.get("text"))
            .and_then(Value::as_str)
        {
            assembled_text.push_str(delta_text);
        }

        // Usage reported in final SSE chunk (OpenAI `stream_options` / Anthropic `message_delta`)
        if let Some(usage) = chunk
            .get("usage")
            .or_else(|| chunk.get("message").and_then(|m| m.get("usage")))
        {
            let total = usage.get("total_tokens").and_then(Value::as_u64).or_else(|| {
                let i = usage
                    .get("input_tokens")
                    .or_else(|| usage.get("prompt_tokens"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let o = usage
                    .get("output_tokens")
                    .or_else(|| usage.get("completion_tokens"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let sum = i.saturating_add(o);
                (sum > 0).then_some(sum)
            });
            if let Some(t) = total {
                token_count = Some(token_count.unwrap_or(0).max(t));
            }
        }
    }

    ParsedLlmResponse {
        model,
        token_count,
        output: if assembled_text.is_empty() {
            Value::Null
        } else {
            Value::String(assembled_text)
        },
        tool_calls: Vec::new(),
    }
}
