//! Streamable HTTP & SSE MCP reverse proxy (`failuremode wrap-http`).
//!
//! Transparently sits in front of remote Streamable HTTP / SSE MCP servers, forwarding
//! JSON and `text/event-stream` responses untouched with zero blocking I/O on the response
//! path while tapping JSON-RPC 2.0 `tools/call` pairs via [`McpSessionTap`] and emitting
//! edge-scrubbed runs fail-open to FailureMode.

use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use axum::body::{Body, Bytes};
use axum::extract::{Request, State};
use axum::http::{header, HeaderName, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Router;
use futures_util::StreamExt;
use tokio::net::TcpListener;
use tokio::sync::mpsc;

use crate::emitter::{CaptureConfig, CaptureEmitter};
use crate::mcp_wrap::{maybe_inject_pagination_nudge, McpSessionTap};

const MAX_TAPPED_MCP_SSE_BYTES: usize = 2 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct McpHttpConfig {
    /// Upstream remote MCP server base URL (e.g. `https://mcp.internal.example`).
    pub upstream_url: String,
    pub capture: CaptureConfig,
    /// Opt-in non-destructive advisory notice when `has_more: true` is returned on JSON responses.
    pub pagination_nudge: bool,
}

#[derive(Clone)]
struct McpHttpState {
    config: Arc<McpHttpConfig>,
    upstream_client: reqwest::Client,
    tap: Arc<Mutex<McpSessionTap>>,
    emitter: CaptureEmitter,
}

/// Builds an Axum router proxying Streamable HTTP / SSE MCP traffic while tapping `tools/call`.
pub fn build_mcp_http_router(config: McpHttpConfig) -> Router {
    let tap = Arc::new(Mutex::new(McpSessionTap::new(config.capture.clone())));
    let emitter = CaptureEmitter::new(config.capture.clone());
    let upstream_client = reqwest::Client::builder()
        .pool_idle_timeout(std::time::Duration::from_secs(90))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());

    let state = McpHttpState {
        config: Arc::new(config),
        upstream_client,
        tap,
        emitter,
    };

    Router::new()
        .fallback(handle_mcp_http_request)
        .with_state(state)
}

/// Starts the standalone Streamable HTTP / SSE MCP wrapper (`failuremode wrap-http`).
pub async fn run_mcp_http_wrapper(
    host: &str,
    port: u16,
    config: McpHttpConfig,
) -> Result<SocketAddr> {
    let bind_addr = format!("{host}:{port}");
    let listener = TcpListener::bind(&bind_addr)
        .await
        .with_context(|| format!("failed to bind MCP HTTP wrapper on '{bind_addr}'"))?;
    let local_addr = listener.local_addr()?;

    tracing::info!(
        listen = %format!("http://{local_addr}"),
        upstream = %config.upstream_url,
        failuremode_server = %config.capture.server_url,
        "FailureMode Streamable HTTP/SSE MCP wrapper started"
    );

    let router = build_mcp_http_router(config);
    axum::serve(listener, router)
        .await
        .context("MCP HTTP wrapper terminated with error")?;
    Ok(local_addr)
}

async fn handle_mcp_http_request(State(state): State<McpHttpState>, req: Request) -> Response {
    let method = req.method().clone();
    let uri = req.uri().clone();
    let path_and_query = uri
        .path_and_query()
        .map(|pq| pq.as_str().to_string())
        .unwrap_or_else(|| "/".to_string());
    let req_headers = req.headers().clone();

    let target_url = format!(
        "{}{}",
        state.config.upstream_url.trim_end_matches('/'),
        path_and_query
    );

    let req_bytes = match axum::body::to_bytes(req.into_body(), 16 * 1024 * 1024).await {
        Ok(b) => b,
        Err(err) => {
            return (
                StatusCode::BAD_REQUEST,
                format!("failed reading MCP request body: {err}"),
            )
                .into_response();
        }
    };

    // Observe outgoing JSON-RPC `tools/call` request before forwarding upstream.
    if let Ok(req_str) = std::str::from_utf8(&req_bytes) {
        if let Ok(mut guard) = state.tap.lock() {
            guard.observe_request_line(req_str);
        }
    }

    let req_method = reqwest::Method::from_bytes(method.as_str().as_bytes())
        .unwrap_or(reqwest::Method::POST);
    let mut outbound = state.upstream_client.request(req_method, &target_url);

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
        outbound = outbound.body(req_bytes);
    }

    let upstream_resp = match outbound.send().await {
        Ok(r) => r,
        Err(err) => {
            return (
                StatusCode::BAD_GATEWAY,
                format!("upstream MCP request failed: {err}"),
            )
                .into_response();
        }
    };

    let status =
        StatusCode::from_u16(upstream_resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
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
            if is_hop_by_hop(&hname) || hname == header::CONTENT_LENGTH {
                continue;
            }
            if let Ok(hval) = HeaderValue::from_bytes(value.as_bytes()) {
                resp_builder = resp_builder.header(hname, hval);
            }
        }
    }

    if is_sse {
        let (tx, rx) = mpsc::channel::<Result<Bytes, Infallible>>(32);
        let mut byte_stream = upstream_resp.bytes_stream();
        let tap = Arc::clone(&state.tap);
        let emitter = state.emitter.clone();

        tokio::spawn(async move {
            let mut tapped = Vec::new();
            while let Some(chunk_res) = byte_stream.next().await {
                match chunk_res {
                    Ok(chunk) => {
                        if tapped.len() < MAX_TAPPED_MCP_SSE_BYTES {
                            let rem = MAX_TAPPED_MCP_SSE_BYTES - tapped.len();
                            tapped.extend_from_slice(&chunk[..chunk.len().min(rem)]);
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
            if tapped.len() >= MAX_TAPPED_MCP_SSE_BYTES {
                let keep = tapped.iter().rposition(|b| *b == b'\n').map_or(0, |at| at + 1);
                tapped.truncate(keep);
            }

            // Parse every SSE `data:` JSON-RPC frame through `McpSessionTap` and emit fail-open.
            let text = String::from_utf8_lossy(&tapped);
            for line in text.lines() {
                if let Some(data) = line.strip_prefix("data:").map(str::trim) {
                    if data.is_empty() || data == "[DONE]" {
                        continue;
                    }
                    let maybe_run = tap
                        .lock()
                        .ok()
                        .and_then(|mut guard| guard.observe_response_line(data));
                    if let Some(mut run) = maybe_run {
                        run.attributes.insert(
                            "capture.adapter".to_string(),
                            serde_json::Value::String("mcp_http_sse".to_string()),
                        );
                        emitter.spawn_emit(run);
                    }
                }
            }
        });

        let stream = futures_util::stream::unfold(rx, |mut rx| async move {
            rx.recv().await.map(|item| (item, rx))
        });
        return resp_builder
            .body(Body::from_stream(stream))
            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
    }

    let resp_bytes = match upstream_resp.bytes().await {
        Ok(b) => b,
        Err(err) => {
            return (
                StatusCode::BAD_GATEWAY,
                format!("failed reading upstream MCP response: {err}"),
            )
                .into_response();
        }
    };

    let mut outbound_bytes = resp_bytes.clone();
    if let Ok(resp_str) = std::str::from_utf8(&resp_bytes) {
        let maybe_run = state
            .tap
            .lock()
            .ok()
            .and_then(|mut guard| guard.observe_response_line(resp_str));
        if let Some(mut run) = maybe_run {
            run.attributes.insert(
                "capture.adapter".to_string(),
                serde_json::Value::String("mcp_http".to_string()),
            );
            state.emitter.spawn_emit(run);
        }

        if state.config.pagination_nudge {
            if let Some(nudged) = maybe_inject_pagination_nudge(resp_str) {
                outbound_bytes = Bytes::from(nudged);
            }
        }
    }

    resp_builder
        .body(Body::from(outbound_bytes))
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
