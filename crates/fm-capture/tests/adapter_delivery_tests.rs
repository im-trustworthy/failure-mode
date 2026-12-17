//! `failuremode wrap`, `wrap-http` and `proxy` fail open, and must not fail in silence.
//!
//! When the companion cannot take a run, these adapters keep it and count it through the
//! same record the Claude Code hook uses, so `failuremode status` and `failuremode doctor`
//! show it. While capture is paused they send nothing and add to the tally of runs not
//! recorded. None of that may hold up the agent or the proxy they watch.
//!
//! Every server here is started by the test on a free local port, and every file is in a
//! scratch folder.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::post;
use axum::{Json, Router};
use chrono::Utc;
use fm_capture::claude_hook::{note_hook_event_while_paused, read_hook_status, HookPaths, HookStatus};
use fm_capture::llm_proxy::{build_proxy_router, ProxyConfig, UpstreamProvider};
use fm_capture::mcp_http::{build_mcp_http_router, McpHttpConfig};
use fm_capture::mcp_wrap::McpSessionTap;
use fm_capture::pause::{self, PauseState};
use fm_capture::{CaptureConfig, CaptureEmitter};
use fm_core::{RunIdentity, UnredactedRun};
use serde_json::{json, Value};
use tokio::net::TcpListener;
use uuid::Uuid;

const SYNTHETIC_PRIVKEY: &str =
    "0x4c0883a69102937d6231471b5dbb6204fe5129617082792ae468d01a3f362318";

/// A scratch FailureMode data folder that is deleted when the test ends.
struct DataDir {
    path: PathBuf,
}

impl DataDir {
    fn new(label: &str) -> Self {
        let path = std::env::temp_dir().join(format!("fm-adapter-{label}-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&path).expect("create scratch folder");
        Self { path }
    }

    fn paths(&self) -> HookPaths {
        HookPaths::under(&self.path)
    }

    fn status(&self) -> Option<HookStatus> {
        read_hook_status(&self.paths().status_file).expect("readable status")
    }

    fn waiting_files(&self) -> Vec<PathBuf> {
        std::fs::read_dir(self.paths().undelivered_dir)
            .map(|entries| entries.flatten().map(|e| e.path()).collect())
            .unwrap_or_default()
    }

    /// Waits until the delivery record says what the test expects.
    async fn wait_for(&self, what: &str, done: impl Fn(&HookStatus) -> bool) -> HookStatus {
        for _ in 0..250 {
            if let Some(status) = self.status() {
                if done(&status) {
                    return status;
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("never saw: {what}. Last record: {:?}", self.status());
    }
}

impl Drop for DataDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// A stand-in for the companion that keeps what it is sent.
struct Collector {
    url: String,
    runs: Arc<Mutex<Vec<Value>>>,
}

impl Collector {
    async fn start_on(listener: TcpListener, answer: StatusCode) -> Self {
        let runs: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
        let app = Router::new()
            .route(
                "/v1/runs",
                post(
                    move |State(runs): State<Arc<Mutex<Vec<Value>>>>, Json(body): Json<Value>| async move {
                        if answer.is_success() {
                            runs.lock().unwrap().push(body);
                        }
                        answer
                    },
                ),
            )
            .with_state(Arc::clone(&runs));
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Self { url, runs }
    }

    fn received(&self) -> usize {
        self.runs.lock().unwrap().len()
    }
}

/// An address on this machine where nothing is listening, and the means to listen there later.
async fn silent_address() -> (String, std::net::SocketAddr) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener);
    (format!("http://{addr}"), addr)
}

fn config(agent: &str, server_url: &str, data_dir: Option<&Path>) -> CaptureConfig {
    let mut cfg = CaptureConfig::local_default(agent);
    cfg.server_url = server_url.to_string();
    cfg.api_key = None;
    cfg.timeout_ms = 500;
    cfg.data_dir = data_dir.map(Path::to_path_buf);
    cfg
}

fn a_run(agent: &str) -> UnredactedRun {
    let mut run = UnredactedRun::new(RunIdentity::local("local", "alex", agent));
    run.final_output = json!({ "note": format!("signed with {SYNTHETIC_PRIVKEY}") });
    run
}

fn pause_now(data: &DataDir) -> PathBuf {
    let pause_file = pause::pause_file_in(&data.path);
    pause::write_pause(
        &pause_file,
        &PauseState {
            paused_at: Utc::now(),
            until: None,
            reason: Some("customer demo".to_string()),
        },
    )
    .unwrap();
    pause_file
}

#[tokio::test]
async fn a_run_the_companion_cannot_take_is_kept_counted_and_sent_later() {
    let data = DataDir::new("keep");
    let (url, addr) = silent_address().await;
    let emitter = CaptureEmitter::new(config("wrapped-agent", &url, Some(&data.path)));

    // The companion is down for two runs.
    assert!(!emitter.emit_fail_open(a_run("wrapped-agent")).await);
    assert!(!emitter.emit_fail_open(a_run("wrapped-agent")).await);
    let status = data.status().expect("a delivery record is written");
    assert_eq!(status.undelivered_count, 2);
    assert_eq!(status.last_error.as_deref(), Some("connection refused"));
    assert!(status.first_undelivered_at.is_some());
    assert!(status.last_delivered_at.is_none());
    assert_eq!(status.dropped_count, 0);

    // What is kept was scrubbed first.
    let waiting = data.waiting_files();
    assert_eq!(waiting.len(), 2);
    for file in &waiting {
        let text = std::fs::read_to_string(file).unwrap();
        assert!(!text.contains(SYNTHETIC_PRIVKEY), "a kept run must already be scrubbed");
    }

    // The companion comes back on the same address. The next run gets through and takes
    // the two waiting runs with it.
    let listener = TcpListener::bind(addr).await.expect("listen where the adapter points");
    let collector = Collector::start_on(listener, StatusCode::ACCEPTED).await;
    assert_eq!(collector.url, url);
    assert!(emitter.emit_fail_open(a_run("wrapped-agent")).await);
    assert_eq!(collector.received(), 3);
    let status = data.status().unwrap();
    assert_eq!(status.undelivered_count, 0);
    assert!(status.first_undelivered_at.is_none());
    assert!(status.last_error.is_none());
    assert!(status.last_delivered_at.is_some());
    assert!(data.waiting_files().is_empty());
}

#[tokio::test]
async fn a_run_the_companion_refuses_for_good_is_counted_as_given_up_on() {
    let data = DataDir::new("refused");
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let collector = Collector::start_on(listener, StatusCode::UNPROCESSABLE_ENTITY).await;
    let emitter = CaptureEmitter::new(config("proxied-agent", &collector.url, Some(&data.path)));

    assert!(!emitter.emit_fail_open(a_run("proxied-agent")).await);
    let status = data.status().unwrap();
    assert_eq!(status.undelivered_count, 0, "sending the same run again cannot help");
    assert_eq!(status.dropped_count, 1);
    assert!(status.last_dropped_at.is_some());
    assert_eq!(
        status.last_dropped_reason.as_deref(),
        Some("the server answered HTTP 422 and will not take the run")
    );
    assert!(data.waiting_files().is_empty());
}

#[tokio::test]
async fn while_capture_is_paused_an_adapter_sends_nothing_and_counts_the_run() {
    let data = DataDir::new("paused");
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let collector = Collector::start_on(listener, StatusCode::ACCEPTED).await;
    let emitter = CaptureEmitter::new(config("wrapped-agent", &collector.url, Some(&data.path)));
    let pause_file = pause_now(&data);

    assert!(!emitter.emit_fail_open(a_run("wrapped-agent")).await);
    assert!(!emitter.emit_fail_open(a_run("wrapped-agent")).await);
    assert_eq!(collector.received(), 0, "nothing is sent while paused");
    assert_eq!(pause::not_recorded_count(&pause_file), 2);
    assert!(data.waiting_files().is_empty(), "a paused run is not kept for later either");
    assert!(data.status().is_none());

    // Resumed: the next run is sent.
    pause::clear_pause(&pause_file).unwrap();
    pause::clear_not_recorded(&pause_file);
    assert!(emitter.emit_fail_open(a_run("wrapped-agent")).await);
    assert_eq!(collector.received(), 1);
}

#[tokio::test]
async fn without_a_data_folder_nothing_is_written() {
    // Library users who build an emitter themselves get the old behaviour: fail open.
    let (url, _) = silent_address().await;
    let emitter = CaptureEmitter::new(config("sdk-agent", &url, None));
    assert!(emitter.config().data_dir.is_none());
    assert!(!emitter.emit_fail_open(a_run("sdk-agent")).await);
}

#[tokio::test]
async fn the_wrapper_waits_for_a_run_that_is_still_being_saved_and_not_a_moment_longer() {
    let data = DataDir::new("wrap");
    let (url, _) = silent_address().await;
    let cfg = config("stdio-mcp", &url, Some(&data.path));
    let emitter = CaptureEmitter::new(cfg.clone());

    // With nothing in flight the wait is over at once: no delay is added to a clean exit.
    let started = Instant::now();
    emitter.wait_for_pending(Duration::from_secs(5)).await;
    assert!(started.elapsed() < Duration::from_millis(50), "{:?}", started.elapsed());

    // One tool call through the same tap `failuremode wrap` uses.
    let mut tap = McpSessionTap::new(cfg);
    tap.observe_request_line(
        &json!({
            "jsonrpc": "2.0", "id": 7, "method": "tools/call",
            "params": { "name": "crm.search", "arguments": { "signer_key": SYNTHETIC_PRIVKEY } }
        })
        .to_string(),
    );
    let run = tap
        .observe_response_line(
            &json!({
                "jsonrpc": "2.0", "id": 7,
                "result": { "content": [{ "type": "text", "text": "{\"items\": [1, 2]}" }] }
            })
            .to_string(),
        )
        .expect("a finished tool call is a run");

    // The wrapped program has exited and the wrapper is about to leave.
    emitter.spawn_emit(run);
    emitter.wait_for_pending(Duration::from_secs(5)).await;
    let status = data.status().expect("the run was saved before the wrapper left");
    assert_eq!(status.undelivered_count, 1);
    assert_eq!(data.waiting_files().len(), 1);
    assert!(!std::fs::read_to_string(&data.waiting_files()[0])
        .unwrap()
        .contains(SYNTHETIC_PRIVKEY));
}

#[tokio::test]
async fn the_proxy_answers_as_always_and_counts_what_the_companion_did_not_take() {
    let data = DataDir::new("proxy");
    let (down, _) = silent_address().await;

    let upstream = Router::new().route(
        "/v1/chat/completions",
        post(|| async {
            Json(json!({
                "model": "grok-4",
                "choices": [{ "message": { "role": "assistant", "content": "Done." } }],
                "usage": { "total_tokens": 12 }
            }))
        }),
    );
    let upstream_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream_addr = upstream_listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(upstream_listener, upstream).await;
    });

    let proxy = build_proxy_router(ProxyConfig {
        provider: UpstreamProvider::Xai,
        upstream_url: Some(format!("http://{upstream_addr}")),
        capture: config("proxied-agent", &down, Some(&data.path)),
        self_heal_retries: 0,
    });
    let proxy_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_addr = proxy_listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(proxy_listener, proxy).await;
    });

    let client = reqwest::Client::new();
    let call = || {
        client
            .post(format!("http://{proxy_addr}/v1/chat/completions"))
            .json(&json!({
                "model": "grok-4",
                "messages": [{ "role": "user", "content": format!("Sign with {SYNTHETIC_PRIVKEY}") }]
            }))
            .send()
    };

    // The companion is down. The caller still gets the model's answer, untouched.
    let resp = call().await.unwrap();
    assert_eq!(resp.status(), 200);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["choices"][0]["message"]["content"], "Done.");

    let status = data.wait_for("one run waiting", |s| s.undelivered_count == 1).await;
    assert_eq!(status.last_error.as_deref(), Some("connection refused"));
    assert!(!std::fs::read_to_string(&data.waiting_files()[0])
        .unwrap()
        .contains(SYNTHETIC_PRIVKEY));

    // Paused: the answer is the same, nothing more is kept, and the run is counted.
    let pause_file = pause_now(&data);
    let resp = call().await.unwrap();
    assert_eq!(resp.status(), 200);
    for _ in 0..250 {
        if pause::not_recorded_count(&pause_file) == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(pause::not_recorded_count(&pause_file), 1);
    assert_eq!(data.status().unwrap().undelivered_count, 1);
}

#[tokio::test]
async fn the_http_wrapper_answers_as_always_and_counts_what_the_companion_did_not_take() {
    let data = DataDir::new("wrap-http");
    let (down, _) = silent_address().await;

    let remote_mcp = Router::new().route(
        "/mcp",
        post(|Json(req): Json<Value>| async move {
            Json(json!({
                "jsonrpc": "2.0",
                "id": req.get("id").cloned().unwrap_or(json!(1)),
                "result": { "content": [{ "type": "text", "text": "{\"items\": [1, 2]}" }] }
            }))
        }),
    );
    let up_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let up_addr = up_listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(up_listener, remote_mcp).await;
    });

    let wrapper = build_mcp_http_router(McpHttpConfig {
        upstream_url: format!("http://{up_addr}"),
        capture: config("remote-mcp", &down, Some(&data.path)),
        pagination_nudge: false,
    });
    let wrapper_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let wrapper_addr = wrapper_listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(wrapper_listener, wrapper).await;
    });

    let resp = reqwest::Client::new()
        .post(format!("http://{wrapper_addr}/mcp"))
        .json(&json!({
            "jsonrpc": "2.0", "id": 11, "method": "tools/call",
            "params": { "name": "crm.search", "arguments": { "private_key": SYNTHETIC_PRIVKEY } }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["id"], 11);
    assert_eq!(body["result"]["content"][0]["text"], "{\"items\": [1, 2]}");

    let status = data.wait_for("one run waiting", |s| s.undelivered_count == 1).await;
    assert_eq!(status.last_error.as_deref(), Some("connection refused"));
    assert_eq!(data.waiting_files().len(), 1);
}

// ---------------------------------------------------------------------------------------
// The Claude Code hook while paused
// ---------------------------------------------------------------------------------------

fn tool_event(session: &str) -> String {
    json!({
        "session_id": session,
        "hook_event_name": "PostToolUse",
        "tool_name": "crm_search",
        "tool_input": { "signer_key": SYNTHETIC_PRIVKEY },
        "tool_response": { "items": [1, 2, 3] }
    })
    .to_string()
}

fn stop_event(session: &str) -> String {
    json!({ "session_id": session, "hook_event_name": "Stop", "last_assistant_message": "Done." })
        .to_string()
}

#[test]
fn the_hook_counts_one_run_per_session_that_ended_while_paused_and_writes_nothing_down() {
    let data = DataDir::new("hook-paused");
    let paths = data.paths();
    let pause_file = pause_now(&data);

    // Two tool calls and the end of the run: one run not recorded.
    assert!(!note_hook_event_while_paused(&tool_event("s1"), None, &paths, &pause_file));
    assert!(!note_hook_event_while_paused(&tool_event("s1"), None, &paths, &pause_file));
    assert_eq!(pause::not_recorded_count(&pause_file), 0, "a run is counted when it ends");
    assert!(note_hook_event_while_paused(&stop_event("s1"), None, &paths, &pause_file));
    assert_eq!(pause::not_recorded_count(&pause_file), 1);

    // Nothing the agent did was written anywhere.
    assert!(!paths.sessions_dir.exists(), "nothing is buffered while paused");
    let mut everything = String::new();
    let mut pending = vec![data.path.clone()];
    while let Some(dir) = pending.pop() {
        for entry in std::fs::read_dir(&dir).unwrap().flatten() {
            if entry.path().is_dir() {
                pending.push(entry.path());
            } else {
                everything.push_str(&std::fs::read_to_string(entry.path()).unwrap_or_default());
            }
        }
    }
    assert!(!everything.contains(SYNTHETIC_PRIVKEY));
    assert!(!everything.contains("crm_search"));

    // A second `Stop` for the same run, or a `Stop` with no tool use, is not another run.
    assert!(!note_hook_event_while_paused(&stop_event("s1"), None, &paths, &pause_file));
    assert!(!note_hook_event_while_paused(&stop_event("quiet"), None, &paths, &pause_file));
    assert_eq!(pause::not_recorded_count(&pause_file), 1);

    // A run that began before the pause and ends inside it is thrown away and counted.
    std::fs::create_dir_all(&paths.sessions_dir).unwrap();
    let buffered = paths.sessions_dir.join("s2.jsonl");
    std::fs::write(&buffered, "{}\n").unwrap();
    assert!(note_hook_event_while_paused(&stop_event("s2"), Some("stop"), &paths, &pause_file));
    assert!(!buffered.exists());
    assert_eq!(pause::not_recorded_count(&pause_file), 2);

    // The tally and the notes for unfinished runs start again with the next pause.
    assert!(!note_hook_event_while_paused(&tool_event("s3"), None, &paths, &pause_file));
    pause::clear_pause(&pause_file).unwrap();
    pause::clear_not_recorded(&pause_file);
    assert_eq!(pause::not_recorded_count(&pause_file), 0);
    let pause_file = pause_now(&data);
    assert!(!note_hook_event_while_paused(&stop_event("s3"), None, &paths, &pause_file));
    assert_eq!(pause::not_recorded_count(&pause_file), 0);
}

// ---- A server that answers "too large" ------------------------------------------------------

/// A stand-in for a companion behind something with a small size limit: a run over `limit`
/// bytes is refused with HTTP 413, and every request is counted.
struct SmallLimit {
    url: String,
    taken: Arc<Mutex<Vec<Value>>>,
    refused: Arc<Mutex<Vec<usize>>>,
}

impl SmallLimit {
    async fn start(limit: usize) -> Self {
        let taken: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
        let refused: Arc<Mutex<Vec<usize>>> = Arc::new(Mutex::new(Vec::new()));
        let (taken_in, refused_in) = (Arc::clone(&taken), Arc::clone(&refused));
        let app = Router::new()
            .route(
                "/v1/runs",
                post(move |body: axum::body::Bytes| {
                    let (taken, refused) = (Arc::clone(&taken_in), Arc::clone(&refused_in));
                    async move {
                        if body.len() > limit {
                            refused.lock().unwrap().push(body.len());
                            return StatusCode::PAYLOAD_TOO_LARGE;
                        }
                        taken.lock().unwrap().push(serde_json::from_slice(&body).unwrap());
                        StatusCode::ACCEPTED
                    }
                }),
            )
            .layer(axum::extract::DefaultBodyLimit::disable());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Self { url, taken, refused }
    }
}

/// Plain words, `bytes` long.
fn prose(bytes: usize) -> String {
    let line = "The export lists every open order with its owner and the date it was last changed.\n";
    line.repeat(bytes / line.len() + 1)[..bytes].to_string()
}

fn a_run_with_results(agent: &str, sizes: &[usize]) -> UnredactedRun {
    let mut run = UnredactedRun::new(RunIdentity::local("local", "alex", agent));
    run.spans = sizes
        .iter()
        .enumerate()
        .map(|(index, size)| {
            serde_json::from_value(json!({
                "id": format!("span-{index}"),
                "name": "tool.export",
                "kind": "tool",
                "started_at": Utc::now(),
                "ended_at": Utc::now(),
                "status": "ok",
                "input": { "page": index },
                "output": prose(*size),
                "attributes": { "pagination.has_more": index == 0 },
            }))
            .unwrap()
        })
        .collect();
    run.final_output = json!("All pages were exported.");
    run
}

#[tokio::test]
async fn a_run_answered_too_large_is_shortened_and_sent_once_more() {
    let data = DataDir::new("too-large");
    // Larger than a hard-shortened run, smaller than this one.
    let server = SmallLimit::start(1024 * 1024).await;
    let emitter = CaptureEmitter::new(config("wrapped-agent", &server.url, Some(&data.path)));

    let run = a_run_with_results("wrapped-agent", &[900_000, 600_000, 20_000]);
    assert!(emitter.emit_fail_open(run).await, "the shortened run is taken");

    assert_eq!(server.refused.lock().unwrap().len(), 1, "the whole run was tried once");
    let taken = server.taken.lock().unwrap();
    assert_eq!(taken.len(), 1, "and the shortened run once");
    let run = &taken[0];

    // The largest result is a note, and that was enough. Every span is still there with
    // its input and its attributes, and the other results are whole.
    let spans = run["spans"].as_array().unwrap();
    assert_eq!(spans.len(), 3);
    assert_eq!(
        spans[0]["output"],
        json!("[Not stored: result too large to keep, 900000 bytes of text]")
    );
    assert_eq!(spans[1]["output"].as_str().unwrap().len(), 600_000);
    assert_eq!(spans[2]["output"].as_str().unwrap().len(), 20_000);
    assert_eq!(spans[0]["attributes"]["pagination.has_more"], json!(true));
    assert_eq!(spans[0]["input"], json!({ "page": 0 }));
    assert_eq!(run["final_output"], json!("All pages were exported."));
    assert_eq!(
        run["attributes"]["failuremode.shortened"],
        json!({ "results_not_stored": 1, "bytes_not_stored": 900_000 })
    );

    // Nothing was lost and nothing is waiting.
    let status = data.status().expect("a delivery record");
    assert_eq!(status.dropped_count, 0);
    assert_eq!(status.undelivered_count, 0);
    assert!(status.last_delivered_at.is_some());
}

#[tokio::test]
async fn a_run_still_too_large_after_shortening_is_counted_as_lost_with_the_reason() {
    let data = DataDir::new("still-too-large");
    let server = SmallLimit::start(2_000).await;
    let emitter = CaptureEmitter::new(config("wrapped-agent", &server.url, Some(&data.path)));

    let run = a_run_with_results("wrapped-agent", &[900_000, 600_000]);
    assert!(!emitter.emit_fail_open(run).await);

    assert_eq!(server.refused.lock().unwrap().len(), 2, "tried whole, then shortened, then no more");
    let status = data.status().expect("a delivery record");
    assert_eq!(status.dropped_count, 1);
    assert_eq!(
        status.last_dropped_reason.as_deref(),
        Some("the server answered HTTP 413 and will not take the run")
    );
    assert!(data.waiting_files().is_empty(), "a run the server will not take is not kept");
}

#[tokio::test]
async fn a_kept_run_answered_too_large_is_shortened_when_it_is_sent_again() {
    let data = DataDir::new("kept-too-large");
    let (url, addr) = silent_address().await;
    let emitter = CaptureEmitter::new(config("wrapped-agent", &url, Some(&data.path)));

    // The companion is down, so the run is kept whole.
    assert!(!emitter.emit_fail_open(a_run_with_results("wrapped-agent", &[900_000, 600_000])).await);
    assert_eq!(data.waiting_files().len(), 1);

    // It comes back behind a small limit. The next run gets through and takes the kept one
    // with it, shortened.
    let listener = TcpListener::bind(addr).await.expect("the same address is free again");
    let taken: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let taken_in = Arc::clone(&taken);
    let app = Router::new()
        .route(
            "/v1/runs",
            post(move |body: axum::body::Bytes| {
                let taken = Arc::clone(&taken_in);
                async move {
                    if body.len() > 1024 * 1024 {
                        return StatusCode::PAYLOAD_TOO_LARGE;
                    }
                    taken.lock().unwrap().push(serde_json::from_slice(&body).unwrap());
                    StatusCode::ACCEPTED
                }
            }),
        )
        .layer(axum::extract::DefaultBodyLimit::disable());
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    assert!(emitter.emit_fail_open(a_run("wrapped-agent")).await);
    let status = data.status().unwrap();
    assert_eq!(status.undelivered_count, 0);
    assert_eq!(status.dropped_count, 0);
    let taken = taken.lock().unwrap();
    assert_eq!(taken.len(), 2);
    assert_eq!(taken[1]["attributes"]["failuremode.shortened"]["results_not_stored"], json!(1));
}
