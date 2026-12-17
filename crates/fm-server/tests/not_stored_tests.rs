//! Binary data is not stored, and an oversized run is shortened and shown, never dropped.
//!
//! The companion runs inside each test on a free local port with an in-memory database, and
//! every file is in a scratch folder.

use std::path::PathBuf;
use std::sync::Arc;

use chrono::{Duration, Utc};
use fm_capture::claude_hook::{process_claude_hook_event_at, read_hook_status, HookPaths};
use fm_capture::CaptureConfig;
use fm_server::kept_runs::show_lost_runs;
use fm_server::state::SyncConfig;
use fm_server::sync::flush_outbox_once;
use fm_server::{build_router, AppState};
use fm_store::SqliteStore;
use reqwest::Client;
use serde_json::{json, Value};
use tokio::net::TcpListener;
use uuid::Uuid;

struct Companion {
    base: String,
    state: AppState,
    http: Client,
    scratch: PathBuf,
}

impl Companion {
    async fn start() -> Self {
        Self::start_syncing_to(None).await
    }

    async fn start_syncing_to(hub_url: Option<String>) -> Self {
        let store = Arc::new(SqliteStore::in_memory().await.expect("in-memory sqlite"));
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("a free local port");
        let base = format!("http://{}", listener.local_addr().expect("local address"));
        let mut state = AppState::local(store);
        state.sync_config = hub_url.map(|url| SyncConfig::new(url, None, 3600));
        // Hook runs are handed over without waiting, and this worker judges them.
        state.ingest_queue.spawn_worker(state.clone());
        let router = build_router(state.clone());
        tokio::spawn(async move {
            let _ = axum::serve(
                listener,
                router.into_make_service_with_connect_info::<std::net::SocketAddr>(),
            )
            .await;
        });
        let scratch = std::env::temp_dir().join(format!("fm-not-stored-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&scratch).expect("a scratch folder");
        Self {
            base,
            state,
            http: Client::new(),
            scratch,
        }
    }

    fn paths(&self) -> HookPaths {
        HookPaths::under(&self.scratch)
    }

    async fn get(&self, path: &str) -> Value {
        self.http
            .get(format!("{}{path}", self.base))
            .send()
            .await
            .expect("the companion answers")
            .json()
            .await
            .expect("the answer is JSON")
    }

    async fn text(&self, path: &str) -> String {
        self.http
            .get(format!("{}{path}", self.base))
            .send()
            .await
            .expect("the companion answers")
            .text()
            .await
            .expect("the answer is text")
    }

    /// Sends a whole Claude Code session through the hook and returns the stored run.
    async fn hook_session(&self, agent_id: &str, tools: Vec<(&str, Value, Value)>, closing: &str) -> Value {
        let mut cfg = CaptureConfig::local_default(agent_id);
        cfg.server_url = self.base.clone();
        cfg.api_key = None;
        cfg.department_id = "local".to_string();
        cfg.user_id = "tester".to_string();
        cfg.host_id = "test-host".to_string();
        cfg.timeout_ms = 20_000;
        let session_id = Uuid::new_v4().to_string();
        let paths = self.paths();
        for (tool, input, response) in tools {
            let event = json!({
                "session_id": session_id,
                "hook_event_name": "PostToolUse",
                "tool_name": tool,
                "tool_input": input,
                "tool_response": response,
            });
            process_claude_hook_event_at(&event.to_string(), None, cfg.clone(), &paths)
                .await
                .expect("the hook takes the event");
        }
        let stop = json!({
            "session_id": session_id,
            "hook_event_name": "Stop",
            "stop_hook_active": false,
            "last_assistant_message": closing,
        });
        let sent = process_claude_hook_event_at(&stop.to_string(), None, cfg, &paths)
            .await
            .expect("the hook takes the stop");
        assert!(sent, "the companion took the run");

        for _ in 0..1200 {
            let list = self.get(&format!("/v1/runs?agent_id={agent_id}&limit=10")).await;
            if let Some(id) = list["runs"].as_array().and_then(|r| r.first()).and_then(|r| r["run_id"].as_str()) {
                return self.get(&format!("/v1/runs/{id}")).await;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        panic!("the hook run for {agent_id} never arrived");
    }

    async fn ingest(&self, run: &Value) -> Value {
        let response = self
            .http
            .post(format!("{}/v1/runs", self.base))
            .json(run)
            .send()
            .await
            .expect("post run");
        assert!(response.status().is_success(), "ingest returned {}", response.status());
        response.json().await.expect("the analyzed run is JSON")
    }
}

impl Drop for Companion {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.scratch);
    }
}

/// Plain words, `bytes` long.
fn prose(bytes: usize) -> String {
    let line = "The export lists every open order with its owner and the date it was last changed.\n";
    line.repeat(bytes / line.len() + 1)[..bytes].to_string()
}

/// Base64 of `len` bytes that start like a PNG file.
fn png(len: usize) -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut bytes = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR".to_vec();
    let mut state = 0x2545_f491u32;
    while bytes.len() < len {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        bytes.push((state >> 8) as u8);
    }
    bytes.truncate(len - len % 3);
    bytes
        .chunks(3)
        .flat_map(|c| {
            [
                ALPHABET[(c[0] >> 2) as usize] as char,
                ALPHABET[(((c[0] & 3) << 4) | (c[1] >> 4)) as usize] as char,
                ALPHABET[(((c[1] & 15) << 2) | (c[2] >> 6)) as usize] as char,
                ALPHABET[(c[2] & 63) as usize] as char,
            ]
        })
        .collect()
}

fn active_codes(problems: &Value) -> Vec<String> {
    problems["active"]
        .as_array()
        .map(|list| list.iter().filter_map(|p| p["code"].as_str().map(str::to_string)).collect())
        .unwrap_or_default()
}

#[tokio::test]
async fn a_claude_code_session_over_the_size_limit_is_stored_shortened_and_marked() {
    let companion = Companion::start().await;
    let orders: Vec<Value> = (0..4).map(|i| json!({"id": i, "state": "open"})).collect();

    // About 9.7 MB of text results and one screenshot: more than a run may hold.
    let detail = companion
        .hook_session(
            "export-agent",
            vec![
                ("mcp__shop__list_orders", json!({"state": "open"}), json!({"orders": orders})),
                ("mcp__docs__export", json!({"doc": "a"}), json!(prose(3_700_000))),
                ("mcp__docs__export", json!({"doc": "b"}), json!(prose(3_200_000))),
                ("mcp__docs__export", json!({"doc": "c"}), json!(prose(2_800_000))),
                (
                    "Read",
                    json!({"file_path": "/work/chart.png"}),
                    json!({"type": "image", "file": {"base64": png(600_000), "type": "image/png"}}),
                ),
            ],
            "Exported the three documents. There are 4 open orders.",
        )
        .await;

    // The run is stored, with every tool call, and nothing was lost or left waiting.
    let run = &detail["analyzed"]["run"];
    let spans = run["spans"].as_array().expect("spans");
    assert_eq!(spans.len(), 5);
    let record = read_hook_status(&companion.paths().status_file).unwrap().expect("a delivery record");
    assert_eq!(record.dropped_count, 0);
    assert_eq!(record.undelivered_count, 0);

    // The largest result is a note. The others are whole, and the list is still a list.
    assert_eq!(
        spans[1]["output"],
        json!("[Not stored: result too large to keep, 3700000 bytes of text]")
    );
    assert_eq!(spans[2]["output"].as_str().unwrap().len(), 3_200_000);
    assert_eq!(spans[3]["output"].as_str().unwrap().len(), 2_800_000);
    assert_eq!(spans[0]["output"]["orders"].as_array().unwrap().len(), 4);
    assert_eq!(spans[1]["input"], json!({"doc": "a"}));
    assert_eq!(spans[1]["status"], json!("ok"));

    // The run says it was shortened and by how much, and that an image was not stored.
    assert_eq!(
        run["attributes"]["failuremode.shortened"],
        json!({"results_not_stored": 1, "bytes_not_stored": 3_700_000})
    );
    assert_eq!(spans[4]["output"]["file"]["base64"], json!("[Not stored: image, image/png, 600000 bytes]"));
    assert_eq!(run["redaction_summary"]["binary_not_stored"], json!(1));
    assert_eq!(run["redaction_summary"]["binary_bytes_not_stored"], json!(600_000));

    // It is judged on what was kept, and it says what was not checked.
    let report = &detail["analyzed"]["report"];
    assert_eq!(report["status"], json!("caveat"));
    assert_eq!(report["operator"]["badge"], json!("Needs review"));
    let coverage = &detail["analyzed"]["tier1"]["coverage"];
    assert_eq!(coverage["tool_calls"], json!(5));
    assert_eq!(coverage["inspected"], json!(3));
    assert_eq!(coverage["too_large_to_keep"], json!(1));
    assert_eq!(coverage["skipped_workspace"], json!(1));
    assert_eq!(coverage["without_result"], json!(0));
    // The reason is said once, and the next step is to check that part.
    assert_eq!(
        report["operator"]["what_happened"],
        json!("This run was shortened: 1 result (3.5 MB of text) was too large to keep. 1 of them came from outside tools, so that text was not checked.")
    );
    assert!(report["operator"]["next_step"]
        .as_str()
        .unwrap()
        .starts_with("Part of this run was too large to keep and was not checked. Check that part yourself before you rely on it."));
    let findings = detail["analyzed"]["tier1"]["findings"].as_array().unwrap();
    assert_eq!(findings.len(), 1);
    assert_eq!(findings[0]["evidence"]["reason"], json!("results_too_large"));
    assert_eq!(findings[0]["span_ids"], json!([spans[1]["id"]]));
    let evidence = report["engineering"]["evidence_summary"].as_str().unwrap();
    assert!(evidence.contains("Shortened: This run was shortened: 1 result (3.5 MB of text) was too large to keep."), "{evidence}");
    assert!(evidence.contains("1 image or other binary payload not stored (586 KB)"), "{evidence}");

    // The Markdown bundle says both, and shows the notes as sentences.
    let run_id = run["id"].as_str().unwrap();
    let markdown = companion.text(&format!("/v1/runs/{run_id}/report?format=markdown&audience=engineering")).await;
    assert!(markdown.contains("**Images and other binary data not stored:** `1` (586 KB)"), "{markdown}");
    assert!(markdown.contains("**Shortened:** This run was shortened: 1 result (3.5 MB of text) was too large to keep."), "{markdown}");
    assert!(markdown.contains("Result too large to keep: 3.5 MB of text. Not stored."), "{markdown}");
    assert!(!markdown.contains("iVBORw0KGgo"));

    // The replay fixture is still a fixture, with the notes in place of what was left out.
    let fixture = companion.get(&format!("/v1/runs/{run_id}/replay-fixture")).await;
    let flat = fixture.to_string();
    assert!(flat.contains("[Not stored: result too large to keep, 3700000 bytes of text]"));
    assert!(flat.contains("[Not stored: image, image/png, 600000 bytes]"));
    assert!(!flat.contains("iVBORw0KGgo"));

    // And it is listed where people look: the dashboard's system problems.
    let problems = companion.get("/v1/system/problems").await;
    assert_eq!(active_codes(&problems), vec!["run_shortened"]);
    let problem = &problems["active"][0];
    assert_eq!(
        problem["message"],
        json!("Some runs were too large to keep whole, so their largest results were left out.")
    );
    assert_eq!(
        problem["detail"],
        json!("Most recent: agent export-agent, 1 result left out, 3.5 MB of text.")
    );
    assert!(problem["next_step"].as_str().unwrap().starts_with("Open the run under Runs"));
    let health = companion.get("/healthz").await;
    assert_eq!(health["system_problem_count"], json!(1));
}

#[tokio::test]
async fn a_run_from_a_sender_with_no_size_limit_is_shortened_on_arrival() {
    let companion = Companion::start().await;
    let start = Utc::now() - Duration::seconds(60);
    let span = |id: &str, output: Value| {
        json!({
            "id": id, "parent_id": null, "name": "search_documents", "kind": "tool",
            "started_at": start, "ended_at": start + Duration::milliseconds(300),
            "status": "ok", "input": {"q": "contracts"}, "output": output,
            "attributes": {}, "error": null,
        })
    };
    let run = json!({
        "id": Uuid::new_v4(),
        "identity": {
            "department_id": "local", "user_id": "tester", "host_id": "test-host",
            "agent_id": "sdk-agent", "deployment_mode": "local",
        },
        "started_at": start, "ended_at": Utc::now(), "status": "ok",
        "spans": [
            span("s1", json!(prose(5_000_000))),
            span("s2", json!(prose(4_500_000))),
            span("s3", json!({"content": [
                {"type": "text", "text": "Two contracts matched."},
                {"type": "image", "data": png(900_000), "mimeType": "image/png"},
            ]})),
        ],
        "final_output": "Two contracts matched.",
        "attributes": {},
    });

    let analyzed = companion.ingest(&run).await;
    let spans = analyzed["run"]["spans"].as_array().unwrap();
    assert_eq!(spans.len(), 3);
    assert_eq!(spans[0]["output"], json!("[Not stored: result too large to keep, 5000000 bytes of text]"));
    assert_eq!(spans[1]["output"].as_str().unwrap().len(), 4_500_000);
    assert_eq!(
        spans[2]["output"]["content"][1],
        json!({"type": "image", "data": "[Not stored: image, image/png, 900000 bytes]", "mimeType": "image/png"})
    );
    assert_eq!(analyzed["run"]["attributes"]["failuremode.shortened"]["results_not_stored"], json!(1));
    assert_eq!(analyzed["run"]["redaction_summary"]["binary_not_stored"], json!(1));
    assert_eq!(analyzed["tier1"]["coverage"]["too_large_to_keep"], json!(1));
    assert_eq!(analyzed["tier1"]["coverage"]["inspected"], json!(2));
    assert_eq!(analyzed["report"]["status"], json!("caveat"));
    assert_eq!(active_codes(&companion.get("/v1/system/problems").await), vec!["run_shortened"]);
}

#[tokio::test]
async fn a_run_whose_only_outside_result_was_too_large_has_nothing_checked_and_says_why() {
    let companion = Companion::start().await;
    let detail = companion
        .hook_session(
            "one-big-result",
            vec![
                ("mcp__docs__export", json!({"doc": "a"}), json!(prose(8_600_000))),
                ("Bash", json!({"command": "wc -l export.txt"}), json!({"stdout": "104000 export.txt", "stderr": ""})),
            ],
            "The export has 104000 lines.",
        )
        .await;

    let coverage = &detail["analyzed"]["tier1"]["coverage"];
    assert_eq!(coverage["inspected"], json!(0));
    assert_eq!(coverage["too_large_to_keep"], json!(1));
    let report = &detail["analyzed"]["report"];
    assert_eq!(report["status"], json!("healthy"));
    let what = report["operator"]["what_happened"].as_str().unwrap();
    assert!(
        what.contains("There were no outside tool results to check: FailureMode recorded 2 tool calls and the outside result was too large to keep."),
        "{what}"
    );
    assert!(what.contains("This run was shortened: 1 result (8.2 MB of text) was too large to keep."), "{what}");
    assert!(report["operator"]["next_step"].as_str().unwrap().starts_with("Part of this run was too large to keep and was not checked."));
}

#[tokio::test]
async fn an_ordinary_run_is_not_shortened_and_opens_no_problem() {
    let companion = Companion::start().await;
    let detail = companion
        .hook_session(
            "ordinary-agent",
            vec![("mcp__shop__list_orders", json!({"state": "open"}), json!({"orders": [{"id": 1}, {"id": 2}]}))],
            "There are 2 open orders.",
        )
        .await;
    let run = &detail["analyzed"]["run"];
    assert!(run["attributes"].get("failuremode.shortened").is_none());
    assert!(run["redaction_summary"].get("binary_not_stored").is_none());
    assert!(detail["analyzed"]["tier1"]["coverage"].get("too_large_to_keep").is_none());
    assert_eq!(
        detail["analyzed"]["report"]["operator"]["next_step"],
        json!("No action needed. You can use this output as normal.")
    );
    assert!(active_codes(&companion.get("/v1/system/problems").await).is_empty());
}

#[tokio::test]
async fn a_run_lost_for_good_is_listed_with_the_system_problems() {
    let companion = Companion::start().await;
    let paths = companion.paths();

    // No delivery record, or one with nothing lost: no problem.
    show_lost_runs(&companion.state, &paths);
    assert!(active_codes(&companion.get("/v1/system/problems").await).is_empty());

    let lost_at = (Utc::now() - Duration::hours(3)).format("%Y-%m-%dT%H:%M:%SZ").to_string();
    std::fs::write(
        &paths.status_file,
        json!({
            "undelivered_count": 0,
            "first_undelivered_at": null,
            "last_undelivered_at": null,
            "last_error": null,
            "last_delivered_at": lost_at,
            "dropped_count": 2,
            "last_dropped_at": lost_at,
            "last_dropped_reason": "the server answered HTTP 413 and will not take the run",
        })
        .to_string(),
    )
    .unwrap();

    // Read twice, as the companion does every minute: still one problem, still two runs.
    show_lost_runs(&companion.state, &paths);
    show_lost_runs(&companion.state, &paths);
    let problems = companion.get("/v1/system/problems").await;
    assert_eq!(active_codes(&problems), vec!["run_lost"]);
    let problem = &problems["active"][0];
    assert_eq!(problem["count"], json!(2));
    assert_eq!(problem["message"], json!("Some runs were lost before FailureMode could record them."));
    assert_eq!(
        problem["detail"],
        json!("Most recent reason: the server answered HTTP 413 and will not take the run")
    );
    assert!(problem["next_step"].as_str().unwrap().contains("failuremode doctor"));
    assert_eq!(problem["last_seen"].as_str().unwrap()[..19], lost_at[..19]);
}

/// A stand-in hub that takes every batch and keeps what it was sent, as sent.
async fn stand_in_hub() -> (String, Arc<std::sync::Mutex<Vec<Vec<u8>>>>) {
    let received: Arc<std::sync::Mutex<Vec<Vec<u8>>>> = Arc::default();
    let keep = received.clone();
    let router = axum::Router::new()
        .route(
            "/v1/sync/batch",
            axum::routing::post(move |body: axum::body::Bytes| {
                let keep = keep.clone();
                async move {
                    keep.lock().unwrap().push(body.to_vec());
                    axum::Json(json!({"accepted": 0}))
                }
            }),
        )
        .layer(axum::extract::DefaultBodyLimit::disable());
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("a free local port");
    let url = format!("http://{}", listener.local_addr().expect("local address"));
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    (url, received)
}

fn a_run_with_text_results(agent_id: &str, results: &[usize]) -> Value {
    let start = Utc::now() - Duration::seconds(60);
    let spans: Vec<Value> = results
        .iter()
        .enumerate()
        .map(|(i, bytes)| {
            json!({
                "id": format!("s{i}"), "parent_id": null, "name": "search_documents", "kind": "tool",
                "started_at": start, "ended_at": start + Duration::milliseconds(300),
                "status": "ok", "input": {"q": "contracts"}, "output": prose(*bytes),
                "attributes": {}, "error": null,
            })
        })
        .collect();
    json!({
        "id": Uuid::new_v4(),
        "identity": {
            "department_id": "local", "user_id": "tester", "host_id": "test-host",
            "agent_id": agent_id, "deployment_mode": "local",
        },
        "started_at": start, "ended_at": Utc::now(), "status": "ok",
        "spans": spans,
        "final_output": "Two contracts matched.",
        "attributes": {},
    })
}

#[tokio::test]
async fn runs_go_to_a_hub_in_requests_it_will_take_and_without_binary_data() {
    const HUB_LIMIT: usize = 16 * 1024 * 1024;
    let (hub_url, received) = stand_in_hub().await;
    let companion = Companion::start_syncing_to(Some(hub_url)).await;

    // Three runs of about 6.5 MB each: within the limit one by one, far over it together.
    for agent in ["hub-a", "hub-b", "hub-c"] {
        companion.ingest(&a_run_with_text_results(agent, &[2_200_000, 2_200_000, 2_100_000])).await;
    }

    // A run as an earlier build could have queued it: an image still in a tool result.
    let small = companion.ingest(&a_run_with_text_results("hub-old", &[2_000])).await;
    let mut bundle: fm_core::SyncBundle =
        serde_json::from_value(json!({"analyzed": small, "feedback": []})).expect("a bundle");
    let image = png(300_000);
    bundle.analyzed.run.id = Uuid::new_v4();
    bundle.analyzed.run.spans[0].output = Some(json!({"content": [
        {"type": "image", "data": image, "mimeType": "image/png"},
    ]}));
    companion.state.store.enqueue_sync_bundle(&bundle).await.expect("queued");

    let flush = flush_outbox_once(&companion.state).await.expect("the flush runs");
    assert_eq!((flush.attempted, flush.synced, flush.failed), (5, 5, 0));

    let received: Vec<Vec<u8>> = received.lock().unwrap().clone();
    assert!(received.len() >= 2, "one request would have been over the hub's limit");
    let mut runs = 0;
    for body in received.iter() {
        assert!(body.len() < HUB_LIMIT, "a request of {} bytes", body.len());
        let batch: Value = serde_json::from_slice(body).expect("a batch");
        runs += batch["bundles"].as_array().unwrap().len();
        let text = String::from_utf8_lossy(body);
        assert!(!text.contains(&image[..64]), "an image left this computer");
    }
    assert_eq!(runs, 5);
    let all = received.iter().map(|b| String::from_utf8_lossy(b).into_owned()).collect::<String>();
    assert!(all.contains("[Not stored: image, image/png, 300000 bytes]"));
    assert!(active_codes(&companion.get("/v1/system/problems").await).is_empty());
}

#[tokio::test]
async fn binary_data_in_runs_stored_by_an_earlier_version_is_taken_out_once() {
    use fm_server::strip_stored::strip_stored_binary;
    use fm_store::Store;

    // A run judged the usual way, to take the shape of a stored run from.
    let companion = Companion::start().await;
    let judged = companion.ingest(&a_run_with_text_results("old-agent", &[2_000])).await;
    let mut old: fm_core::AnalyzedRun = serde_json::from_value(judged).expect("an analyzed run");

    // The same run as an earlier version stored it: a screenshot still in a tool result.
    let image = png(3_000_000);
    old.run.id = Uuid::new_v4();
    old.run.spans[0].output = Some(json!({"content": [
        {"type": "text", "text": "Two contracts matched."},
        {"type": "image", "data": image, "mimeType": "image/png"},
    ]}));
    let mut plain = old.clone();
    plain.run.id = Uuid::new_v4();
    plain.run.spans[0].output = Some(json!("Two contracts matched."));

    let db = companion.scratch.join("old.db");
    let store = SqliteStore::connect(db.to_str().unwrap()).await.expect("a scratch database");
    store.save_analyzed_run(&old).await.unwrap();
    store.save_analyzed_run(&plain).await.unwrap();
    store
        .enqueue_sync_bundle(&fm_core::SyncBundle { analyzed: old.clone(), feedback: vec![] })
        .await
        .unwrap();
    let size_before = store.storage_stats().await.unwrap().db_size_bytes;
    let row_before = store.list_runs(&Default::default()).await.unwrap();

    // Looking changes nothing.
    let looked = strip_stored_binary(&store, false).await.unwrap();
    assert!(!looked.applied);
    assert_eq!((looked.runs_read, looked.runs_with_binary, looked.queued_with_binary), (2, 1, 1));
    assert_eq!((looked.payloads, looked.bytes), (2, 6_000_000));
    assert_eq!(looked.lines()[1], "Found 2 images or other binary payloads (5.7 MB) in 2 runs. Nothing was changed.");
    assert_eq!(store.get_analyzed_run(old.run.id, None).await.unwrap().unwrap(), old);
    assert!(store.list_audit_events_by_action("maintenance.binary_stripped", None, 10).await.unwrap().is_empty());

    // Applying replaces the image with a note and leaves the rest of the run as it was.
    let applied = strip_stored_binary(&store, true).await.unwrap();
    assert_eq!((applied.payloads, applied.bytes, applied.compacted), (2, 6_000_000, Some(true)));
    let now = store.get_analyzed_run(old.run.id, None).await.unwrap().unwrap();
    assert_eq!(
        now.run.spans[0].output,
        Some(json!({"content": [
            {"type": "text", "text": "Two contracts matched."},
            {"type": "image", "data": "[Not stored: image, image/png, 3000000 bytes]", "mimeType": "image/png"},
        ]}))
    );
    assert_eq!(now.run.redaction_summary.binary_not_stored, 1);
    assert_eq!(now.report.engineering.redaction_summary, now.run.redaction_summary);
    assert_eq!(now.report.status, old.report.status);
    assert_eq!(now.tier1, old.tier1);
    assert_eq!(store.list_runs(&Default::default()).await.unwrap(), row_before);
    assert_eq!(store.get_analyzed_run(plain.run.id, None).await.unwrap().unwrap(), plain);
    let queued = store.list_outbox_page(0, 10).await.unwrap();
    assert_eq!(queued.len(), 1);
    assert!(!queued[0].payload_json.contains(&image[..64]));
    assert!(queued[0].payload_json.contains("[Not stored: image, image/png, 3000000 bytes]"));

    // The old bytes are gone from the file, and the change is in the audit log.
    let size_after = store.storage_stats().await.unwrap().db_size_bytes;
    assert!(size_after + 7_000_000 < size_before, "{size_before} bytes before, {size_after} after");
    let raw = std::fs::read(&db).unwrap();
    assert!(!raw.windows(64).any(|w| w == &image.as_bytes()[..64]), "the image is still in the file");
    let audit = store.list_audit_events_by_action("maintenance.binary_stripped", None, 10).await.unwrap();
    assert_eq!(audit.len(), 1);
    assert_eq!(audit[0].details["payloads"], json!(2));
    assert!(store.verify_audit_chain().await.unwrap());

    // A second pass finds nothing, and writes nothing.
    let again = strip_stored_binary(&store, true).await.unwrap();
    assert_eq!((again.runs_read, again.payloads, again.compacted), (2, 0, None));
    assert_eq!(again.lines()[1], "No image or other binary data was found. Nothing to do.");
    assert_eq!(store.list_audit_events_by_action("maintenance.binary_stripped", None, 10).await.unwrap().len(), 1);
}

#[tokio::test]
async fn a_shortened_run_stays_verified_when_only_the_agents_own_results_were_left_out() {
    let companion = Companion::start().await;
    let detail = companion
        .hook_session(
            "own-tools-agent",
            vec![
                ("mcp__shop__list_orders", json!({"state": "open"}), json!({"orders": [{"id": 1}, {"id": 2}]})),
                ("Bash", json!({"command": "cat export.txt"}), json!({"stdout": prose(8_600_000), "stderr": ""})),
            ],
            "There are 2 open orders.",
        )
        .await;
    let run = &detail["analyzed"]["run"];
    assert_eq!(run["attributes"]["failuremode.shortened"]["results_not_stored"], json!(1));
    let report = &detail["analyzed"]["report"];
    assert_eq!(report["status"], json!("healthy"));
    assert!(detail["analyzed"]["tier1"]["findings"].as_array().unwrap().is_empty());
    assert!(detail["analyzed"]["tier1"]["coverage"].get("too_large_to_keep").is_none());
    let what = report["operator"]["what_happened"].as_str().unwrap();
    assert!(what.ends_with("This run was shortened: 1 result (8.3 MB of text) was too large to keep."), "{what}");
    assert_eq!(
        report["operator"]["next_step"],
        json!("The results left out came from the agent's own workspace tools, which FailureMode does not check. Judge the output as you normally would.")
    );
}

#[tokio::test]
async fn a_shortened_run_that_the_rules_flagged_stays_a_silent_failure() {
    let companion = Companion::start().await;
    let detail = companion
        .hook_session(
            "flagged-agent",
            vec![
                ("mcp__docs__export", json!({"doc": "a"}), json!(prose(8_600_000))),
                (
                    "mcp__crm__search",
                    json!({"q": "leads"}),
                    json!({"isError": true, "content": [{"type": "text", "text": "HTTP 504 Gateway Timeout"}]}),
                ),
            ],
            "Exported the document and found 14 leads.",
        )
        .await;
    assert_eq!(detail["analyzed"]["report"]["status"], json!("silent_failure"));
    let findings = detail["analyzed"]["tier1"]["findings"].as_array().unwrap();
    assert!(findings.iter().all(|f| f["evidence"]["reason"] != json!("results_too_large")));
    let what = detail["analyzed"]["report"]["operator"]["what_happened"].as_str().unwrap();
    assert!(what.contains("This run was shortened: 1 result (8.2 MB of text) was too large to keep."), "{what}");
}
