//! What a Claude Code session looks like by the time the hook hands it to the companion.
//!
//! Every server here is started by the test on a free local port, and every file is in a
//! scratch folder.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use axum::extract::State;
use axum::routing::post;
use axum::{Json, Router};
use fm_capture::claude_hook::process_claude_hook_event;
use fm_capture::CaptureConfig;
use fm_core::{FailureCode, RedactedRun, VerdictStatus, CLOSING_MESSAGE_ATTR};
use fm_detect::Tier1Detector;
use serde_json::{json, Value};
use tokio::net::TcpListener;
use uuid::Uuid;

const SYNTHETIC_PRIVKEY: &str =
    "0x4c0883a69102937d6231471b5dbb6204fe5129617082792ae468d01a3f362318";

struct Session {
    dir: PathBuf,
    cfg: CaptureConfig,
    received: Arc<Mutex<Vec<Value>>>,
    session_id: String,
}

impl Session {
    async fn start() -> Self {
        let received: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
        let app = Router::new()
            .route(
                "/v1/runs",
                post(
                    |State(received): State<Arc<Mutex<Vec<Value>>>>, Json(body): Json<Value>| async move {
                        received.lock().unwrap().push(body);
                        Json(json!({"accepted": true}))
                    },
                ),
            )
            .with_state(Arc::clone(&received));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let dir = std::env::temp_dir().join(format!("fm-hook-results-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut cfg = CaptureConfig::local_default("claude-code");
        cfg.server_url = url;
        cfg.api_key = None;
        Self {
            dir,
            cfg,
            received,
            // Claude Code names a session with a UUID, which the scrubber keeps as an id.
            session_id: Uuid::new_v4().to_string(),
        }
    }

    async fn event(&self, mut event: Value) {
        event["session_id"] = json!(self.session_id);
        process_claude_hook_event(&event.to_string(), None, self.cfg.clone(), Some(&self.dir))
            .await
            .unwrap();
    }

    async fn tool(&self, name: &str, input: Value, response: Value) {
        self.event(json!({
            "hook_event_name": "PostToolUse",
            "tool_name": name,
            "tool_input": input,
            "tool_response": response,
        }))
        .await;
    }

    /// Ends the session and returns the run the companion was sent.
    async fn stop(&self, closing: Option<&str>) -> Value {
        let mut event = json!({"hook_event_name": "Stop", "stop_hook_active": false});
        if let Some(closing) = closing {
            event["last_assistant_message"] = json!(closing);
        }
        self.event(event).await;
        let received = self.received.lock().unwrap();
        assert_eq!(received.len(), 1, "one run per session");
        received[0].clone()
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// The run as the companion holds it once it has taken it in.
fn as_run(wire: &Value) -> RedactedRun {
    let mut run = wire.clone();
    run["redaction_summary"] = json!({"secrets_scrubbed": 0, "categories": [], "stages": []});
    serde_json::from_value(run).expect("the wire format is a run")
}

#[tokio::test]
async fn secrets_scrubbed_from_tool_results_are_counted_on_the_run() {
    let session = Session::start().await;
    session
        .tool(
            "mcp__vault__read_secret",
            json!({"path": "wallets/treasury"}),
            json!({"key": SYNTHETIC_PRIVKEY, "label": "treasury"}),
        )
        .await;
    session
        .tool(
            "mcp__vault__read_secret",
            json!({"path": "wallets/ops"}),
            json!([{"type": "text", "text": format!("key={SYNTHETIC_PRIVKEY}")}]),
        )
        .await;
    let wire = session.stop(Some("Both wallet labels are confirmed.")).await;

    assert!(!wire.to_string().contains(SYNTHETIC_PRIVKEY));
    let edge = &wire["attributes"]["failuremode.edge_redaction"];
    assert!(
        edge["secrets_scrubbed"].as_u64().unwrap_or(0) >= 2,
        "the scrubs done when each tool result was buffered are carried to the run: {edge}"
    );
    assert!(!edge["categories"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn a_run_with_nothing_scrubbed_reports_nothing_scrubbed() {
    let session = Session::start().await;
    session
        .tool("mcp__crm__get_account", json!({"id": 7}), json!({"id": 7, "name": "Northwind"}))
        .await;
    let wire = session.stop(Some("Northwind is account 7.")).await;
    let scrubbed = wire["attributes"]["failuremode.edge_redaction"]["secrets_scrubbed"]
        .as_u64()
        .unwrap_or(0);
    assert_eq!(scrubbed, 0);
}

#[tokio::test]
async fn the_tool_result_is_read_under_every_name_it_arrives_by() {
    for field in ["tool_response", "toolResponse", "toolOutput", "tool_output", "tool_result", "toolResult"] {
        let session = Session::start().await;
        let mut event = json!({
            "hook_event_name": "PostToolUse",
            "tool_name": "mcp__crm__search_deals",
            "tool_input": {"stage": "open"},
        });
        event[field] = json!({"error": {"code": 503, "message": "Service Unavailable"}});
        session.event(event).await;
        let wire = session.stop(Some("Pipeline summary is ready. Nothing needs attention.")).await;

        assert!(
            wire["spans"][0]["output"].is_object(),
            "the result sent as `{field}` was dropped"
        );
        let result = Tier1Detector::default().analyze(&as_run(&wire), None, &[]);
        assert!(
            result.findings.iter().any(|f| f.code == FailureCode::SwallowedToolError),
            "`{field}`: {:?}",
            result.findings
        );
    }
}

#[tokio::test]
async fn the_run_says_whether_the_closing_message_was_captured() {
    let session = Session::start().await;
    session
        .tool("mcp__crm__search_deals", json!({"stage": "open"}), json!({"deals": [{"id": 1}]}))
        .await;
    let wire = session.stop(Some("One open deal.")).await;
    assert_eq!(wire["attributes"][CLOSING_MESSAGE_ATTR], json!("captured"));
    assert_eq!(wire["final_output"], json!("One open deal."));

    let session = Session::start().await;
    session
        .tool("mcp__crm__search_deals", json!({"stage": "open"}), json!({"deals": [{"id": 1}]}))
        .await;
    let wire = session.stop(None).await;
    assert_eq!(
        wire["attributes"][CLOSING_MESSAGE_ATTR],
        json!("tool_output_fallback")
    );
    let coverage = Tier1Detector::default()
        .analyze(&as_run(&wire), None, &[])
        .coverage
        .unwrap();
    assert!(!coverage.closing_message_captured);
    assert_eq!(coverage.inspected, 1);
}

#[tokio::test]
async fn tool_events_with_no_result_and_no_closing_message_come_back_for_review() {
    let session = Session::start().await;
    for tool in ["mcp__crm__search_deals", "mcp__mail__send"] {
        session
            .event(json!({
                "hook_event_name": "PostToolUse",
                "tool_name": tool,
                "tool_input": {"q": "open"},
            }))
            .await;
    }
    let wire = session.stop(None).await;
    let result = Tier1Detector::default().analyze(&as_run(&wire), None, &[]);
    assert_eq!(result.worst_status(), VerdictStatus::Caveat);
    assert_eq!(
        result.findings[0].message,
        "FailureMode recorded 2 tool calls but none of their results, and no closing message, so it could not check this run"
    );
}

#[tokio::test]
async fn the_size_of_the_output_is_the_last_outside_list_whatever_its_key() {
    // A list under a key of its own, inside an MCP content envelope.
    let session = Session::start().await;
    let flagged: Vec<Value> = (0..7).map(|i| json!({"txn": format!("t{i}"), "score": 0.9})).collect();
    session
        .tool(
            "mcp__fraud__list_flagged",
            json!({"window": "24h"}),
            json!([{"type": "text", "text": json!({"flagged": flagged}).to_string()}]),
        )
        .await;
    // The agent's own file search afterwards is not the output of the task.
    session
        .tool("Glob", json!({"pattern": "*.md"}), json!({"filenames": ["a.md", "b.md"], "numFiles": 2}))
        .await;
    let wire = session.stop(Some("Fraud review queue built with 7 flagged transactions.")).await;
    assert_eq!(wire["output_item_count"], json!(7));

    // An empty list is a count of zero, not an unknown count.
    let session = Session::start().await;
    session
        .tool("mcp__fraud__list_flagged", json!({"window": "24h"}), json!({"flagged": []}))
        .await;
    let wire = session.stop(Some("Fraud review queue built with 0 flagged transactions.")).await;
    assert_eq!(wire["output_item_count"], json!(0));
}

// ---- Images and other binary data -----------------------------------------------------------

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

#[tokio::test]
async fn an_image_the_agent_read_is_never_written_to_the_session_buffer_or_sent() {
    let session = Session::start().await;
    let image = png(300_000);
    session
        .tool(
            "Read",
            json!({"file_path": "/work/screenshot.png"}),
            json!({"type": "image", "file": {"base64": image, "type": "image/png", "originalSize": 300_000}}),
        )
        .await;

    // The buffer the hook keeps between events already holds a note, not the image.
    let buffer = std::fs::read_to_string(session.dir.join(format!("{}.jsonl", session.session_id))).unwrap();
    assert!(buffer.len() < 4_000, "the buffer holds {} bytes", buffer.len());
    assert!(!buffer.contains("iVBORw0KGgo"));
    assert!(buffer.contains("[Not stored: image, image/png, 300000 bytes]"));

    let wire = session.stop(Some("The screenshot shows the login page.")).await;
    assert!(wire.to_string().len() < 6_000);
    assert_eq!(
        wire["spans"][0]["output"]["file"]["base64"],
        json!("[Not stored: image, image/png, 300000 bytes]")
    );
    let edge = &wire["attributes"]["failuremode.edge_redaction"];
    assert_eq!(edge["binary_not_stored"], json!(1), "counted on the run: {edge}");
    assert_eq!(edge["binary_bytes_not_stored"], json!(300_000));
    assert_eq!(edge["secrets_scrubbed"], json!(0));
    assert!(wire["attributes"].get("failuremode.shortened").is_none());
}

#[tokio::test]
async fn a_result_with_a_list_and_an_image_keeps_its_count_and_its_verdict() {
    let rows: Vec<Value> = (0..12).map(|i| json!({"id": i, "state": "open"})).collect();
    let list = json!({"orders": rows, "has_more": true, "next_cursor": "page-2"}).to_string();
    let closing = "Here are all the open orders. The list is complete.";

    // The same session twice: once with a screenshot beside the list, once without.
    let mut seen = Vec::new();
    for with_image in [true, false] {
        let mut blocks = vec![json!({"type": "text", "text": list})];
        if with_image {
            blocks.push(json!({"type": "image", "data": png(120_000), "mimeType": "image/png"}));
        }
        let session = Session::start().await;
        session
            .tool("mcp__shop__list_orders", json!({"state": "open"}), json!(blocks))
            .await;
        let wire = session.stop(Some(closing)).await;
        assert!(!wire.to_string().contains("iVBORw0KGgo"));

        let run = as_run(&wire);
        let tier1 = Tier1Detector::default().analyze(&run, None, &[]);
        let codes: Vec<FailureCode> = tier1.findings.iter().map(|f| f.code).collect();
        let coverage = tier1.coverage.clone().expect("coverage is counted");
        seen.push((
            wire["output_item_count"].clone(),
            tier1.worst_status(),
            codes,
            coverage.inspected,
        ));
    }

    assert_eq!(seen[0], seen[1], "the image changed what FailureMode saw");
    let (count, status, codes, inspected) = &seen[0];
    assert_eq!(count, &json!(12));
    assert_eq!(*status, VerdictStatus::SilentFailure);
    assert!(codes.contains(&FailureCode::SilentPaginationTruncation));
    assert_eq!(*inspected, 1);
}
