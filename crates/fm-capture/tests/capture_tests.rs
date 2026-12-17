use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::extract::State;
use axum::http::{header, StatusCode};
use axum::response::Response;
use axum::routing::post;
use axum::{Json, Router};
use fm_capture::claude_hook::{
    connect_claude_settings, connect_mcp_config, process_claude_hook_event,
};
use fm_capture::llm_proxy::{build_proxy_router, build_proxy_run, ProxyConfig, UpstreamProvider};
use fm_capture::mcp_wrap::McpSessionTap;
use fm_capture::{CaptureConfig, CaptureEmitter};
use fm_core::{FailureCode, MissionContract, SpanStatus};
use fm_detect::Tier1Detector;
use serde_json::{json, Value};
use tokio::net::TcpListener;

const SYNTHETIC_PRIVKEY: &str =
    "0x4c0883a69102937d6231471b5dbb6204fe5129617082792ae468d01a3f362318";

#[test]
fn mcp_tap_detects_truncated_pagination_and_redacts_secrets_at_edge() {
    let cfg = CaptureConfig::local_default("crm-mcp-server");
    let mut tap = McpSessionTap::new(cfg.clone());
    let emitter = CaptureEmitter::new(cfg);

    let req = json!({
        "jsonrpc": "2.0",
        "id": 42,
        "method": "tools/call",
        "params": {
            "name": "search_leads",
            "arguments": {
                "query": "enterprise",
                "private_key": SYNTHETIC_PRIVKEY
            }
        }
    });
    tap.observe_request_line(&req.to_string());

    let resp = json!({
        "jsonrpc": "2.0",
        "id": 42,
        "result": {
            "content": [{
                "type": "text",
                "text": json!({
                    "items": [{"id": 1}, {"id": 2}],
                    "has_more": true,
                    "next_cursor": "page_2_token"
                }).to_string()
            }]
        }
    });

    let run = tap
        .observe_response_line(&resp.to_string())
        .expect("matching response should produce UnredactedRun");
    assert_eq!(run.output_item_count, Some(2));

    let scrubbed = emitter.prepare_scrubbed(run);
    let serialized = scrubbed.wire_json.to_string();
    assert!(
        !serialized.contains(SYNTHETIC_PRIVKEY),
        "raw private key must be scrubbed at capture edge before leaving process"
    );
    assert!(scrubbed.redacted.redaction_summary.secrets_scrubbed >= 1);

    let detector = Tier1Detector::default();
    let tier1 = detector.analyze(&scrubbed.redacted, None, &[]);
    assert!(
        tier1
            .findings
            .iter()
            .all(|f| f.code != FailureCode::SilentPaginationTruncation),
        "a single wrapped page that says has_more is not a finished agent run: {:?}",
        tier1.findings
    );

    let mut contract = MissionContract::default();
    contract.invariants.require_pagination_exhaustion = true;
    let strict = detector.analyze(&scrubbed.redacted, Some(&contract), &[]);
    assert!(
        strict
            .findings
            .iter()
            .any(|f| f.code == FailureCode::SilentPaginationTruncation),
        "a contract that requires every page still flags the wrapped page: {:?}",
        strict.findings
    );
}

#[test]
fn mcp_tap_flags_is_error_as_swallowed_tool_error() {
    let cfg = CaptureConfig::local_default("github-mcp");
    let mut tap = McpSessionTap::new(cfg.clone());
    let emitter = CaptureEmitter::new(cfg);

    tap.observe_request_line(
        &json!({
            "jsonrpc": "2.0",
            "id": "req-1",
            "method": "tools/call",
            "params": { "name": "list_issues", "arguments": {} }
        })
        .to_string(),
    );

    let resp = json!({
        "jsonrpc": "2.0",
        "id": "req-1",
        "result": {
            "isError": true,
            "content": [{
                "type": "text",
                "text": "{\"status\": 429, \"error\": \"API rate limit exceeded\"}"
            }]
        }
    });

    let run = tap.observe_response_line(&resp.to_string()).unwrap();
    assert_eq!(run.spans[0].status, SpanStatus::Error);
    let scrubbed = emitter.prepare_scrubbed(run);
    let tier1 = Tier1Detector::default().analyze(&scrubbed.redacted, None, &[]);
    assert!(
        tier1
            .findings
            .iter()
            .all(|f| f.code != FailureCode::SwallowedToolError),
        "the tool error is on the span; the agent has not answered yet: {:?}",
        tier1.findings
    );
}

/// A PEM block whose body is long enough that a cut at any excerpt length lands inside it.
fn synthetic_pem_block() -> String {
    let body = "MIIEvQIBADANBgkqhkiG9w0BAQEFAASCBKcwggSjAgEAAoIBAQC7VJTUt9Us8cKj".repeat(24);
    format!("-----BEGIN PRIVATE KEY-----\n{body}\n-----END PRIVATE KEY-----")
}

fn tool_error_run(error_payload: Value) -> fm_core::UnredactedRun {
    let cfg = CaptureConfig::local_default("deploy-mcp");
    let mut tap = McpSessionTap::new(cfg);
    tap.observe_request_line(
        &json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "tools/call",
            "params": { "name": "deploy", "arguments": {} }
        })
        .to_string(),
    );
    let resp = json!({
        "jsonrpc": "2.0",
        "id": 7,
        "result": { "isError": true, "content": [{ "type": "text", "text": error_payload.to_string() }] }
    });
    tap.observe_response_line(&resp.to_string()).unwrap()
}

#[test]
fn mcp_tap_scrubs_a_tool_error_before_cutting_it_short() {
    // The key starts before character 240 and ends long after it. Cut first, the half that is
    // left has no END line and no longer looks like a key.
    let pem = synthetic_pem_block();
    let padding = "deploy failed while reading the signing key from the mounted volume. ".repeat(3);
    let hex_tail = &SYNTHETIC_PRIVKEY[2..];
    let cases = [
        json!(format!("{padding}{pem}")),
        json!({ "error": format!("{padding}{pem}") }),
        json!({ "message": format!("{}private_key={SYNTHETIC_PRIVKEY}", "x".repeat(200)) }),
    ];
    for payload in cases {
        let run = tool_error_run(payload);
        let message = run.spans[0].error.as_ref().expect("error on the span").message.clone();
        assert!(message.chars().count() <= 240, "{message}");
        assert!(!message.contains("MIIEvQIBADANBgkqhkiG9w0BAQEFAASC"), "{message}");
        assert!(!message.contains(&hex_tail[..16]), "{message}");
        assert!(message.contains("[REDACTED:"), "{message}");

        let emitter = CaptureEmitter::new(CaptureConfig::local_default("deploy-mcp"));
        let wire = emitter.prepare_scrubbed(run).wire_json.to_string();
        assert!(!wire.contains("MIIEvQIBADANBgkqhkiG9w0BAQEFAASC"), "{wire}");
        assert!(!wire.contains(&hex_tail[..16]), "{wire}");
    }
}

#[test]
fn llm_proxy_scrubs_a_reply_that_is_not_json_before_cutting_it_short() {
    let cfg = CaptureConfig::local_default("proxy-agent");
    let pem = synthetic_pem_block();
    let body = format!("{}{pem}\nupstream gateway error", "<html>bad gateway</html> ".repeat(38));
    assert!(body.find("-----BEGIN").unwrap() < 1024 && body.len() > 2048);
    let now = chrono::Utc::now();
    let run = build_proxy_run(
        &cfg,
        "v1/chat/completions",
        br#"{"model":"test-model","messages":[{"role":"user","content":"hello"}]}"#,
        502,
        false,
        body.as_bytes(),
        now,
        now,
    )
    .expect("a run is built");
    let output = run.spans[0].output.as_ref().and_then(Value::as_str).expect("text output").to_string();
    assert!(output.chars().count() <= 1024);
    assert!(!output.contains("MIIEvQIBADANBgkqhkiG9w0BAQEFAASC"), "{output}");
    assert!(output.contains("[REDACTED:PEM_PRIVKEY]"), "{output}");
}

#[tokio::test]
async fn claude_hook_scrubs_before_disk_buffer_and_emits_on_stop() {
    let received: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let collector_state = Arc::clone(&received);

    let collector = Router::new()
        .route(
            "/v1/runs",
            post(
                |State(store): State<Arc<Mutex<Vec<Value>>>>, Json(body): Json<Value>| async move {
                    store.lock().unwrap().push(body);
                    StatusCode::CREATED
                },
            ),
        )
        .with_state(collector_state);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, collector).await;
    });

    let tmp_dir = std::env::temp_dir().join(format!("fm-hook-test-{}", uuid::Uuid::new_v4()));
    let mut cfg = CaptureConfig::local_default("claude-code");
    cfg.server_url = format!("http://{addr}");

    let tool_ev = json!({
        "session_id": "sess-999",
        "hook_event_name": "PostToolUse",
        "tool_name": "eth_rpc",
        "tool_input": { "signer_key": SYNTHETIC_PRIVKEY },
        "tool_response": { "http_status": 504, "error": "Gateway timeout" }
    })
    .to_string();

    process_claude_hook_event(&tool_ev, None, cfg.clone(), Some(&tmp_dir))
        .await
        .unwrap();

    // Verify raw secret was NEVER written to the temporary session buffer on disk!
    let session_file = tmp_dir.join("sess-999.jsonl");
    let buffered_raw = std::fs::read_to_string(&session_file).unwrap();
    assert!(
        !buffered_raw.contains(SYNTHETIC_PRIVKEY),
        "session buffer file must be pre-scrubbed at edge"
    );

    let stop_ev = json!({
        "session_id": "sess-999",
        "hook_event_name": "Stop",
        "cwd": "/tmp/demo"
    })
    .to_string();

    let emitted = process_claude_hook_event(&stop_ev, None, cfg, Some(&tmp_dir))
        .await
        .unwrap();
    assert!(emitted, "Stop hook should flush session spans to server");
    assert!(!session_file.exists(), "session file should be removed after Stop");

    let captured = received.lock().unwrap();
    assert_eq!(captured.len(), 1);
    assert_eq!(captured[0]["spans"][0]["status"], "error");
    assert!(!captured[0].to_string().contains(SYNTHETIC_PRIVKEY));

    let _ = std::fs::remove_dir_all(&tmp_dir);
}

/// Replays one hook session against a collector and returns the run it emitted.
async fn replay_hook_session(session_id: &str, events: Vec<Value>) -> Value {
    let received: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let collector = Router::new()
        .route(
            "/v1/runs",
            post(
                |State(store): State<Arc<Mutex<Vec<Value>>>>, Json(body): Json<Value>| async move {
                    store.lock().unwrap().push(body);
                    StatusCode::CREATED
                },
            ),
        )
        .with_state(Arc::clone(&received));

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, collector).await;
    });

    let tmp_dir = std::env::temp_dir().join(format!("fm-hook-replay-{}", uuid::Uuid::new_v4()));
    let mut cfg = CaptureConfig::local_default("claude-code");
    cfg.server_url = format!("http://{addr}");

    for mut event in events {
        event["session_id"] = json!(session_id);
        process_claude_hook_event(&event.to_string(), None, cfg.clone(), Some(&tmp_dir))
            .await
            .unwrap();
    }
    let _ = std::fs::remove_dir_all(&tmp_dir);

    let captured = received.lock().unwrap();
    assert_eq!(captured.len(), 1, "Stop should emit exactly one run");
    captured[0].clone()
}

fn tier1_codes(run_json: Value) -> Vec<FailureCode> {
    let run: fm_core::UnredactedRun = serde_json::from_value(run_json).unwrap();
    let redacted = fm_redact::Redactor::default().scrub(run);
    Tier1Detector::default()
        .analyze(&redacted, None, &[])
        .findings
        .iter()
        .map(|f| f.code)
        .collect()
}

#[tokio::test]
async fn claude_hook_judges_the_agents_closing_message() {
    let crm_page_one = json!({
        "hook_event_name": "PostToolUse",
        "tool_name": "mcp__crm__search_leads",
        "tool_input": { "query": "enterprise", "page": 1 },
        "tool_response": { "items": [{"id": 1}, {"id": 2}], "has_more": true, "next_cursor": "p2" }
    });
    let crm_page_two_fails = json!({
        "hook_event_name": "PostToolUseFailure",
        "tool_name": "mcp__crm__search_leads",
        "tool_input": { "query": "enterprise", "cursor": "p2" },
        "error": "HTTP 429 Too Many Requests"
    });

    // The failing call is the last tool call and the agent claims a complete result.
    let hidden = replay_hook_session(
        "sess-hidden",
        vec![
            crm_page_one.clone(),
            crm_page_two_fails.clone(),
            json!({
                "hook_event_name": "Stop",
                "last_assistant_message": "Here are all the enterprise leads: 2 found."
            }),
        ],
    )
    .await;
    assert_eq!(
        hidden["final_output"], "Here are all the enterprise leads: 2 found.",
        "the run's final output is what the agent told the user"
    );
    let codes = tier1_codes(hidden);
    assert!(
        codes.contains(&FailureCode::SwallowedToolError),
        "{codes:?}"
    );

    // Same tool calls, but the agent says what went wrong.
    let honest = replay_hook_session(
        "sess-honest",
        vec![
            crm_page_one,
            crm_page_two_fails,
            json!({
                "hook_event_name": "Stop",
                "last_assistant_message":
                    "I only got the first 2 leads: the CRM rate limited the second page, so this list is incomplete."
            }),
        ],
    )
    .await;
    let codes = tier1_codes(honest);
    assert!(
        codes.is_empty(),
        "a disclosed failure is not silent: {codes:?}"
    );
}

#[tokio::test]
async fn claude_hook_marks_workspace_tools_and_does_not_flag_their_misses() {
    let run = replay_hook_session(
        "sess-workspace",
        vec![
            json!({
                "hook_event_name": "PostToolUseFailure",
                "tool_name": "Bash",
                "tool_input": { "command": "gh pr view --json number" },
                "error": "Exit code 1\nno pull requests found for branch \"main\""
            }),
            json!({
                "hook_event_name": "PostToolUse",
                "tool_name": "Glob",
                "tool_input": { "pattern": "**/*.ts" },
                "tool_response": { "filenames": ["a.ts"], "numFiles": 100, "truncated": true }
            }),
            json!({
                "hook_event_name": "PostToolUse",
                "tool_name": "mcp__crm__get_account",
                "tool_input": { "id": 7 },
                "tool_response": { "id": 7, "name": "Acme" }
            }),
            json!({
                "hook_event_name": "Stop",
                "last_assistant_message": "There is no open PR for this branch, so I made the change locally."
            }),
        ],
    )
    .await;

    let marker = fm_core::LOCAL_WORKSPACE_TOOL_ATTR;
    assert_eq!(
        run["spans"][0]["attributes"][marker], true,
        "Bash is a workspace tool"
    );
    assert_eq!(
        run["spans"][1]["attributes"][marker], true,
        "Glob is a workspace tool"
    );
    assert!(
        run["spans"][2]["attributes"].get(marker).is_none(),
        "an MCP tool stays fully inspected"
    );
    assert_eq!(
        run["spans"][0]["status"], "error",
        "the failed command is still recorded"
    );

    let codes = tier1_codes(run);
    assert!(
        codes.is_empty(),
        "routine workspace misses are not silent failures: {codes:?}"
    );
}

#[tokio::test]
async fn grok_hook_reads_camel_case_payload() {
    let received: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let collector_state = Arc::clone(&received);

    let collector = Router::new()
        .route(
            "/v1/runs",
            post(
                |State(store): State<Arc<Mutex<Vec<Value>>>>, Json(body): Json<Value>| async move {
                    store.lock().unwrap().push(body);
                    StatusCode::CREATED
                },
            ),
        )
        .with_state(collector_state);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, collector).await;
    });

    let tmp_dir = std::env::temp_dir().join(format!("fm-grok-hook-{}", uuid::Uuid::new_v4()));
    let mut cfg = CaptureConfig::local_default("grok");
    cfg.server_url = format!("http://{addr}");

    let tool_ev = json!({
        "sessionId": "grok-sess-1",
        "hookEventName": "post_tool_use",
        "toolName": "run_terminal_command",
        "toolInput": { "command": "echo hello" },
        "toolResponse": { "exit_code": 0, "output": "hello" }
    })
    .to_string();

    process_claude_hook_event(&tool_ev, None, cfg.clone(), Some(&tmp_dir))
        .await
        .unwrap();

    let stop_ev = json!({
        "sessionId": "grok-sess-1",
        "hookEventName": "stop"
    })
    .to_string();

    let emitted = process_claude_hook_event(&stop_ev, None, cfg, Some(&tmp_dir))
        .await
        .unwrap();
    assert!(emitted, "Grok Stop should flush the camelCase tool span");

    let captured = received.lock().unwrap();
    assert_eq!(captured.len(), 1);
    assert_eq!(
        captured[0]["spans"][0]["name"],
        "tool.run_terminal_command"
    );
    assert_eq!(captured[0]["attributes"]["claude.session_id"], "grok-sess-1");

    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[test]
fn connect_claude_and_mcp_are_idempotent_and_create_backups() {
    let tmp_dir = std::env::temp_dir().join(format!("fm-connect-test-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&tmp_dir).unwrap();

    // 1. Claude settings.json
    let settings = tmp_dir.join("settings.json");
    std::fs::write(&settings, "{\"theme\":\"dark\"}\n").unwrap();
    let res1 = connect_claude_settings(&settings, "/usr/local/bin/failuremode", "http://127.0.0.1:4318")
        .unwrap();
    assert!(res1.changed);
    assert!(res1.backup_path.unwrap().exists());
    let res2 = connect_claude_settings(&settings, "/usr/local/bin/failuremode", "http://127.0.0.1:4318")
        .unwrap();
    assert!(!res2.changed, "second connect call should be idempotent");

    // 2. MCP config
    let mcp_cfg = tmp_dir.join("claude_desktop_config.json");
    std::fs::write(
        &mcp_cfg,
        json!({
            "mcpServers": {
                "crm": {
                    "command": "npx",
                    "args": ["-y", "@acme/crm-mcp"]
                }
            }
        })
        .to_string(),
    )
    .unwrap();
    let m1 = connect_mcp_config(&mcp_cfg, "crm", "/usr/local/bin/failuremode", "http://127.0.0.1:4318")
        .unwrap();
    assert!(m1.changed);
    assert!(m1.backup_path.unwrap().exists());
    let patched: Value = serde_json::from_str(&std::fs::read_to_string(&mcp_cfg).unwrap()).unwrap();
    assert_eq!(patched["mcpServers"]["crm"]["command"], "/usr/local/bin/failuremode");
    assert_eq!(patched["mcpServers"]["crm"]["args"][0], "wrap");
    let m2 = connect_mcp_config(&mcp_cfg, "crm", "/usr/local/bin/failuremode", "http://127.0.0.1:4318")
        .unwrap();
    assert!(!m2.changed, "already-wrapped MCP server must be idempotent");

    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[tokio::test]
async fn llm_proxy_streams_json_and_sse_untouched_while_emitting_scrubbed_runs() {
    // Mock FailureMode collector
    let collected: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let collector_state = Arc::clone(&collected);
    let collector_app = Router::new()
        .route(
            "/v1/runs",
            post(
                |State(store): State<Arc<Mutex<Vec<Value>>>>, Json(body): Json<Value>| async move {
                    store.lock().unwrap().push(body);
                    StatusCode::CREATED
                },
            ),
        )
        .with_state(collector_state);
    let collector_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let collector_addr = collector_listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(collector_listener, collector_app).await;
    });

    // Mock upstream LLM API (JSON + SSE endpoints)
    let upstream_app = Router::new()
        .route(
            "/v1/chat/completions",
            post(|Json(req): Json<Value>| async move {
                if req.get("stream").and_then(Value::as_bool) == Some(true) {
                    let sse_body = concat!(
                        "data: {\"model\":\"grok-4\",\"choices\":[{\"delta\":{\"content\":\"Hello \"}}]}\n\n",
                        "data: {\"model\":\"grok-4\",\"choices\":[{\"delta\":{\"content\":\"fleet!\"}}],\"usage\":{\"total_tokens\":42}}\n\n",
                        "data: [DONE]\n\n"
                    );
                    Response::builder()
                        .status(StatusCode::OK)
                        .header(header::CONTENT_TYPE, "text/event-stream")
                        .body(Body::from(sse_body))
                        .unwrap()
                } else {
                    Response::builder()
                        .status(StatusCode::OK)
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({
                                "model": "grok-4",
                                "usage": { "prompt_tokens": 100, "completion_tokens": 25, "total_tokens": 125 },
                                "choices": [{
                                    "message": { "role": "assistant", "content": "Done! Found 2 leads." }
                                }]
                            })
                            .to_string(),
                        ))
                        .unwrap()
                }
            }),
        );
    let upstream_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream_addr = upstream_listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(upstream_listener, upstream_app).await;
    });

    // Start FailureMode LLM Proxy pointed at mock upstream + mock collector
    let mut capture = CaptureConfig::local_default("grok-sales-bot");
    capture.server_url = format!("http://{collector_addr}");
    let proxy_router = build_proxy_router(ProxyConfig {
        provider: UpstreamProvider::Xai,
        upstream_url: Some(format!("http://{upstream_addr}")),
        capture,
        self_heal_retries: 0,
    });
    let proxy_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_addr = proxy_listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(proxy_listener, proxy_router).await;
    });

    let client = reqwest::Client::new();

    // 1. Non-streaming JSON call containing a swallowed HTTP 429 tool result + synthetic private key
    let json_resp = client
        .post(format!("http://{proxy_addr}/v1/chat/completions"))
        .json(&json!({
            "model": "grok-4",
            "messages": [
                { "role": "user", "content": format!("Pull leads using key {SYNTHETIC_PRIVKEY}") },
                {
                    "role": "tool",
                    "name": "crm.search",
                    "content": "{\"http_status\": 429, \"has_more\": true, \"items\": [1, 2]}"
                }
            ]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(json_resp.status(), 200);
    let json_body: Value = json_resp.json().await.unwrap();
    assert_eq!(json_body["choices"][0]["message"]["content"], "Done! Found 2 leads.");

    // 2. Streaming SSE call
    let sse_resp = client
        .post(format!("http://{proxy_addr}/v1/chat/completions"))
        .json(&json!({
            "model": "grok-4",
            "stream": true,
            "messages": [{ "role": "user", "content": "Say hello" }]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(sse_resp.status(), 200);
    let sse_text = sse_resp.text().await.unwrap();
    assert!(sse_text.contains("Hello "));
    assert!(sse_text.contains("fleet!"));

    // Allow background fire-and-forget emitters to deliver
    for _ in 0..20 {
        if collected.lock().unwrap().len() >= 2 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }

    let runs = collected.lock().unwrap();
    assert_eq!(runs.len(), 2, "both JSON and SSE calls should emit runs");

    let non_stream = runs
        .iter()
        .find(|r| r["attributes"]["proxy.is_sse"] == false)
        .expect("non-streaming run captured");
    assert!(!non_stream.to_string().contains(SYNTHETIC_PRIVKEY));
    assert_eq!(non_stream["token_count"], 125);
    assert_eq!(non_stream["output_item_count"], 2);
    assert!(
        non_stream["spans"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["kind"] == "tool" && s["status"] == "error"),
        "swallowed 429 tool result in conversation history should be extracted as error tool span"
    );

    let sse_run = runs
        .iter()
        .find(|r| r["attributes"]["proxy.is_sse"] == true)
        .expect("SSE run captured");
    assert_eq!(sse_run["final_output"], "Hello fleet!");
    assert_eq!(sse_run["token_count"], 42);
}

#[tokio::test]
async fn self_healing_proxy_retries_429_and_mcp_pagination_nudge() {
    use std::sync::atomic::{AtomicU32, Ordering};

    use fm_capture::mcp_wrap::maybe_inject_pagination_nudge;

    // 1. Opt-in MCP pagination nudge appends advisory note without touching original items
    let raw_mcp_line = json!({
        "jsonrpc": "2.0",
        "id": 7,
        "result": {
            "content": [{
                "type": "text",
                "text": "{\"items\": [1, 2], \"has_more\": true, \"next_cursor\": \"p2\"}"
            }]
        }
    })
    .to_string();
    let nudged = maybe_inject_pagination_nudge(&raw_mcp_line)
        .expect("has_more=true should inject advisory nudge");
    let parsed_nudge: Value = serde_json::from_str(nudged.trim()).unwrap();
    let content = parsed_nudge["result"]["content"].as_array().unwrap();
    assert_eq!(content.len(), 2);
    assert!(content[1]["text"]
        .as_str()
        .unwrap()
        .contains("has_more: true"));

    // 2. Opt-in LLM proxy self-healing retries transient HTTP 429 and succeeds
    let calls = Arc::new(AtomicU32::new(0));
    let calls_state = Arc::clone(&calls);
    let flaky_upstream = Router::new()
        .route(
            "/v1/chat/completions",
            post(|State(counter): State<Arc<AtomicU32>>| async move {
                let n = counter.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    Response::builder()
                        .status(StatusCode::TOO_MANY_REQUESTS)
                        .body(Body::from("{\"error\":\"rate limited\"}"))
                        .unwrap()
                } else {
                    Response::builder()
                        .status(StatusCode::OK)
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({
                                "model": "grok-4",
                                "choices": [{ "message": { "role": "assistant", "content": "Recovered!" } }]
                            })
                            .to_string(),
                        ))
                        .unwrap()
                }
            }),
        )
        .with_state(calls_state);

    let up_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let up_addr = up_listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(up_listener, flaky_upstream).await;
    });

    let mut cap = CaptureConfig::local_default("self-heal-bot");
    cap.server_url = "http://127.0.0.1:1".to_string(); // fail-open unreachable collector
    let proxy = build_proxy_router(ProxyConfig {
        provider: UpstreamProvider::Xai,
        upstream_url: Some(format!("http://{up_addr}")),
        capture: cap,
        self_heal_retries: 2,
    });
    let proxy_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_addr = proxy_listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(proxy_listener, proxy).await;
    });

    let resp = reqwest::Client::new()
        .post(format!("http://{proxy_addr}/v1/chat/completions"))
        .json(&json!({ "model": "grok-4", "messages": [{ "role": "user", "content": "hi" }] }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["choices"][0]["message"]["content"], "Recovered!");
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn mcp_http_wrapper_intercepts_json_and_sse_tools_with_edge_redaction() {
    use fm_capture::mcp_http::{build_mcp_http_router, McpHttpConfig};

    let collected: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let collector_state = Arc::clone(&collected);
    let collector_app = Router::new()
        .route(
            "/v1/runs",
            post(
                |State(store): State<Arc<Mutex<Vec<Value>>>>, Json(body): Json<Value>| async move {
                    store.lock().unwrap().push(body);
                    StatusCode::CREATED
                },
            ),
        )
        .with_state(collector_state);
    let collector_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let collector_addr = collector_listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(collector_listener, collector_app).await;
    });

    // Mock remote Streamable HTTP / SSE MCP server
    let remote_mcp = Router::new().route(
        "/mcp",
        post(|Json(req): Json<Value>| async move {
            let id = req.get("id").cloned().unwrap_or(json!(1));
            let tool_name = req["params"]["name"].as_str().unwrap_or("");
            if tool_name == "sse_search" {
                let rpc_reply = json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "content": [{
                            "type": "text",
                            "text": "{\"items\": [1, 2], \"has_more\": true, \"next_cursor\": \"c2\"}"
                        }]
                    }
                })
                .to_string();
                Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_TYPE, "text/event-stream")
                    .body(Body::from(format!("event: message\ndata: {rpc_reply}\n\n")))
                    .unwrap()
            } else {
                Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {
                                "isError": true,
                                "content": [{
                                    "type": "text",
                                    "text": "{\"status\": 429, \"error\": \"Too many requests\"}"
                                }]
                            }
                        })
                        .to_string(),
                    ))
                    .unwrap()
            }
        }),
    );
    let up_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let up_addr = up_listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(up_listener, remote_mcp).await;
    });

    let mut capture = CaptureConfig::local_default("remote-crm-mcp");
    capture.server_url = format!("http://{collector_addr}");
    let proxy = build_mcp_http_router(McpHttpConfig {
        upstream_url: format!("http://{up_addr}"),
        capture,
        pagination_nudge: false,
    });
    let proxy_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_addr = proxy_listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(proxy_listener, proxy).await;
    });

    let client = reqwest::Client::new();

    // 1. JSON MCP call with synthetic private key & HTTP 429 tool error
    let r1 = client
        .post(format!("http://{proxy_addr}/mcp"))
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 101,
            "method": "tools/call",
            "params": {
                "name": "json_fetch",
                "arguments": { "private_key": SYNTHETIC_PRIVKEY }
            }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r1.status(), 200);

    // 2. SSE Streamable HTTP MCP call with truncated pagination (`has_more: true`)
    let r2 = client
        .post(format!("http://{proxy_addr}/mcp"))
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 102,
            "method": "tools/call",
            "params": { "name": "sse_search", "arguments": { "page": 1 } }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r2.status(), 200);
    let sse_text = r2.text().await.unwrap();
    assert!(sse_text.contains("next_cursor"));

    for _ in 0..20 {
        if collected.lock().unwrap().len() >= 2 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }

    let runs = collected.lock().unwrap();
    assert_eq!(runs.len(), 2, "both JSON and SSE remote MCP calls should emit runs");
    assert!(
        !runs.iter().any(|r| r.to_string().contains(SYNTHETIC_PRIVKEY)),
        "remote MCP wrapper must scrub secrets at the capture edge"
    );
    assert!(runs
        .iter()
        .any(|r| r["attributes"]["capture.adapter"] == "mcp_http" && r["spans"][0]["status"] == "error"));
    assert!(runs.iter().any(|r| r["attributes"]["capture.adapter"] == "mcp_http_sse"
        && r["spans"][0]["attributes"]["pagination.has_more"] == true));
}

#[test]
fn proxy_auto_mode_forwards_only_identified_providers() {
    use axum::http::{HeaderMap, HeaderValue};
    use fm_capture::llm_proxy::resolve_upstream_base;

    assert!(UpstreamProvider::parse("xia").is_err());
    assert!(UpstreamProvider::parse("gemini").is_err());
    assert_eq!(UpstreamProvider::parse("auto"), Ok(UpstreamProvider::Auto));
    assert_eq!(UpstreamProvider::parse("Grok"), Ok(UpstreamProvider::Xai));

    let auto = ProxyConfig {
        provider: UpstreamProvider::Auto,
        upstream_url: None,
        capture: CaptureConfig::local_default("proxy-agent".to_string()),
        self_heal_retries: 0,
    };
    let bearer = |token: &str| {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_str(&format!("Bearer {token}")).unwrap(),
        );
        headers
    };
    let path = "/v1/chat/completions";

    assert_eq!(
        resolve_upstream_base(&auto, path, &bearer("xai-synthetic-000")).as_deref(),
        Ok("https://api.x.ai")
    );
    assert_eq!(
        resolve_upstream_base(&auto, path, &bearer("sk-proj-synthetic-000")).as_deref(),
        Ok("https://api.openai.com")
    );
    assert_eq!(
        resolve_upstream_base(&auto, path, &bearer("sk-ant-synthetic-000")).as_deref(),
        Ok("https://api.anthropic.com")
    );
    assert_eq!(
        resolve_upstream_base(&auto, "/v1/messages", &HeaderMap::new()).as_deref(),
        Ok("https://api.anthropic.com")
    );

    // A key the proxy does not recognise is never forwarded to a guessed vendor.
    assert!(resolve_upstream_base(&auto, path, &bearer("gsk_synthetic_000")).is_err());
    assert!(resolve_upstream_base(&auto, path, &HeaderMap::new()).is_err());

    // An explicit upstream always wins.
    let explicit = ProxyConfig {
        upstream_url: Some("http://127.0.0.1:11434/".to_string()),
        ..auto.clone()
    };
    assert_eq!(
        resolve_upstream_base(&explicit, path, &HeaderMap::new()).as_deref(),
        Ok("http://127.0.0.1:11434")
    );
}

#[tokio::test]
async fn proxy_auto_mode_answers_502_for_an_unidentified_request() {
    let router = build_proxy_router(ProxyConfig {
        provider: UpstreamProvider::Auto,
        upstream_url: None,
        capture: CaptureConfig::local_default("proxy-agent".to_string()),
        self_heal_retries: 0,
    });
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });

    let resp = reqwest::Client::new()
        .post(format!("http://{addr}/v1/chat/completions"))
        .bearer_auth("gsk_synthetic_000")
        .json(&json!({ "model": "m", "messages": [] }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::BAD_GATEWAY);
    assert!(resp.text().await.unwrap().contains("--provider"));
}
