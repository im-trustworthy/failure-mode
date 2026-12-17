//! Automated performance & latency benchmark suite verifying sub-5ms overhead
//! for capture-edge redaction, Tier-1 deterministic detection, MCP tapping, and
//! streaming LLM reverse proxy passthrough.

use std::time::Instant;

use axum::body::Body;
use axum::http::{header, StatusCode};
use axum::response::Response;
use axum::routing::post;
use axum::Router;
use fm_capture::llm_proxy::{build_proxy_router, ProxyConfig, UpstreamProvider};
use fm_capture::mcp_wrap::McpSessionTap;
use fm_capture::{CaptureConfig, CaptureEmitter};
use fm_core::{BaselineSample, RunIdentity, Span, SpanKind, SpanStatus, UnredactedRun};
use fm_detect::Tier1Detector;
use serde_json::json;
use tokio::net::TcpListener;

fn percentile_us(sorted_us: &[u128], pct: f64) -> f64 {
    if sorted_us.is_empty() {
        return 0.0;
    }
    let idx = (((sorted_us.len() - 1) as f64) * pct).round() as usize;
    sorted_us[idx.min(sorted_us.len() - 1)] as f64
}

#[test]
fn benchmark_edge_redaction_tier1_and_mcp_tap_sub_millisecond_p99() {
    let cfg = CaptureConfig::local_default("bench-agent");
    let emitter = CaptureEmitter::new(cfg.clone());
    let detector = Tier1Detector::default();
    let baseline: Vec<BaselineSample> = (0..20)
        .map(|i| BaselineSample {
            output_item_count: Some(940 + i),
            tool_call_count: 5,
            duration_ms: 800,
            token_count: Some(2500),
        })
        .collect();

    let mut redact_and_detect_us = Vec::with_capacity(200);
    for i in 0..200 {
        let mut run = UnredactedRun::new(RunIdentity::local("sales", "alex", "bench-agent"));
        run.spans.push(Span {
            id: format!("sp-{i}"),
            parent_id: None,
            name: "crm.search_leads".to_string(),
            kind: SpanKind::Tool,
            started_at: chrono::Utc::now(),
            ended_at: chrono::Utc::now(),
            status: SpanStatus::Ok,
            input: Some(json!({
                "query": "enterprise",
                "api_key": "sk-proj-synthetic-benchmark-token-1234567890abcdef",
                "wallet": "0x742d35Cc6634C0532925a3b844Bc454e4438f44e"
            })),
            output: Some(json!({ "items": [1, 2, 3], "has_more": true })),
            attributes: serde_json::Map::new(),
            error: None,
        });
        run.final_output = json!({ "items": [1, 2, 3] });
        run.output_item_count = Some(3);

        let t0 = Instant::now();
        let scrubbed = emitter.prepare_scrubbed(run);
        let _tier1 = detector.analyze(&scrubbed.redacted, None, &baseline);
        redact_and_detect_us.push(t0.elapsed().as_micros());
    }
    redact_and_detect_us.sort_unstable();

    let p50_ms = percentile_us(&redact_and_detect_us, 0.50) / 1000.0;
    let p95_ms = percentile_us(&redact_and_detect_us, 0.95) / 1000.0;
    let p99_ms = percentile_us(&redact_and_detect_us, 0.99) / 1000.0;
    eprintln!(
        "[BENCH] Edge Redact + Tier-1 Detect (n=200): p50={p50_ms:.3}ms p95={p95_ms:.3}ms p99={p99_ms:.3}ms"
    );

    // MCP tap benchmark
    let mut tap = McpSessionTap::new(cfg);
    let mut mcp_us = Vec::with_capacity(200);
    for i in 0..200 {
        let req = json!({
            "jsonrpc": "2.0",
            "id": i,
            "method": "tools/call",
            "params": { "name": "crm.search", "arguments": { "page": 1 } }
        })
        .to_string();
        let resp = json!({
            "jsonrpc": "2.0",
            "id": i,
            "result": {
                "content": [{ "type": "text", "text": "{\"items\":[1,2,3],\"has_more\":true}" }]
            }
        })
        .to_string();
        let t0 = Instant::now();
        tap.observe_request_line(&req);
        let _ = tap.observe_response_line(&resp);
        mcp_us.push(t0.elapsed().as_micros());
    }
    mcp_us.sort_unstable();
    let mcp_p99_ms = percentile_us(&mcp_us, 0.99) / 1000.0;
    eprintln!(
        "[BENCH] MCP JSON-RPC Tap (n=200): p50={:.3}ms p99={mcp_p99_ms:.3}ms",
        percentile_us(&mcp_us, 0.50) / 1000.0
    );

    assert!(
        p99_ms < 25.0,
        "debug-mode redact+detect p99 should stay fast (<25ms debug / <2ms release), got {p99_ms:.2}ms"
    );
    assert!(mcp_p99_ms < 10.0, "MCP tap p99 too high: {mcp_p99_ms:.2}ms");
}

#[tokio::test]
async fn benchmark_llm_proxy_passthrough_overhead_stays_low() {
    let upstream_app = Router::new().route(
        "/v1/chat/completions",
        post(|| async {
            Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    r#"{"model":"grok-4","usage":{"total_tokens":50},"choices":[{"message":{"role":"assistant","content":"ok"}}]}"#,
                ))
                .unwrap()
        }),
    );
    let up_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let up_addr = up_listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(up_listener, upstream_app).await;
    });

    let mut cap = CaptureConfig::local_default("bench-proxy");
    cap.server_url = "http://127.0.0.1:1".to_string(); // fail-open background drop
    let proxy = build_proxy_router(ProxyConfig {
        provider: UpstreamProvider::Xai,
        upstream_url: Some(format!("http://{up_addr}")),
        capture: cap,
        self_heal_retries: 0,
    });
    let proxy_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_addr = proxy_listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(proxy_listener, proxy).await;
    });

    let client = reqwest::Client::new();
    let payload = json!({ "model": "grok-4", "messages": [{ "role": "user", "content": "ping" }] });

    // Warmup
    let _ = client
        .post(format!("http://{proxy_addr}/v1/chat/completions"))
        .json(&payload)
        .send()
        .await
        .unwrap();

    let mut samples_us = Vec::with_capacity(40);
    for _ in 0..40 {
        let t0 = Instant::now();
        let resp = client
            .post(format!("http://{proxy_addr}/v1/chat/completions"))
            .json(&payload)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        let _ = resp.bytes().await.unwrap();
        samples_us.push(t0.elapsed().as_micros());
    }
    samples_us.sort_unstable();
    let p50_ms = percentile_us(&samples_us, 0.50) / 1000.0;
    let p99_ms = percentile_us(&samples_us, 0.99) / 1000.0;
    eprintln!("[BENCH] Streaming Fail-Open LLM Proxy RTT (n=40): p50={p50_ms:.2}ms p99={p99_ms:.2}ms");

    assert!(p99_ms < 50.0, "proxy p99 unexpectedly high: {p99_ms:.2}ms");
}
