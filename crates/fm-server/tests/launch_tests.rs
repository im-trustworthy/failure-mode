//! Tests for the pause switch on every way a run can arrive, the daily counts behind the
//! trend chart, one Linear ticket per failure, and the update check.
//!
//! Nothing here touches the real machine or the network. Every server, Linear stand-in and
//! release list is started by the test on a free local port, and every file is in a scratch
//! folder.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration as StdDuration;

use chrono::{Duration, Utc};
use fm_core::{
    AnalyzedRun, OtlpAnyValue, OtlpExportTraceRequest, OtlpKeyValue, OtlpResource,
    OtlpResourceSpans, OtlpScopeSpans, OtlpSpan, OtlpStatus, RunIdentity, Span, SpanKind,
    SpanStatus, SyncBatch, SyncBundle, UnredactedRun, VerdictStatus,
};
use fm_server::capture_pause::{notice_change_made_elsewhere, CapturePause};
use fm_server::cli::bootstrap_api_keys;
use fm_server::lifecycle::pause::{self, PauseReading};
use fm_server::lifecycle::{pause_capture, resume_capture};
use fm_server::routes::{CreateApiKeyResponse, DailyStatsResponse};
use fm_server::updater::{check_for_update_from, CheckFailure, UpdateCheck};
use fm_server::{build_router, AppState};
use fm_store::{SqliteStore, Store};
use reqwest::{Client, StatusCode};
use serde_json::{json, Map, Value};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use uuid::Uuid;

// ---------------------------------------------------------------------------------------
// Scaffolding
// ---------------------------------------------------------------------------------------

struct TestServer {
    base_url: String,
    handle: JoinHandle<()>,
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

async fn spawn_server(state: AppState) -> TestServer {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("local_addr");
    let router = build_router(state);
    let handle = tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            router.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await;
    });
    TestServer {
        base_url: format!("http://{addr}"),
        handle,
    }
}

/// A scratch folder that is deleted when the test ends.
struct Scratch {
    path: PathBuf,
}

impl Scratch {
    fn new(label: &str) -> Self {
        let path = std::env::temp_dir().join(format!("fm-launch-{label}-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&path).expect("create scratch folder");
        Self { path }
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn tool_span(name: &str, output: Value, attributes: Map<String, Value>) -> Span {
    Span {
        id: format!("sp-{}", Uuid::new_v4()),
        parent_id: None,
        name: name.to_string(),
        kind: SpanKind::Tool,
        started_at: Utc::now(),
        ended_at: Utc::now(),
        status: SpanStatus::Ok,
        input: Some(json!({ "page": 1 })),
        output: Some(output),
        attributes,
        error: None,
    }
}

/// A run with nothing wrong with it.
fn clean_run(department: &str, agent: &str) -> UnredactedRun {
    let mut run = UnredactedRun::new(RunIdentity::local(department, "alex", agent));
    run.spans.push(tool_span(
        "crm.get_account",
        json!({ "id": "acct-1", "name": "Stratos Aerospace" }),
        Map::new(),
    ));
    run.final_output = json!({ "account": "Stratos Aerospace" });
    run.output_item_count = Some(1);
    run
}

/// A run that stops after the first page of a paginated tool without saying so.
fn truncated_run(department: &str, agent: &str) -> UnredactedRun {
    let mut run = UnredactedRun::new(RunIdentity::local(department, "alex", agent));
    let mut attrs = Map::new();
    attrs.insert("pagination.has_more".to_string(), json!(true));
    attrs.insert("pagination.next_cursor".to_string(), json!("cursor_p2"));
    run.spans.push(tool_span(
        "crm.list_accounts",
        json!({ "items": [1, 2, 3], "has_more": true, "next_cursor": "cursor_p2" }),
        attrs,
    ));
    run.final_output = json!({ "items": [1, 2, 3] });
    run.output_item_count = Some(3);
    run
}

/// Moves a run to noon UTC a number of days ago, so the day it belongs to is never in doubt.
fn days_ago(mut run: UnredactedRun, days: i64) -> UnredactedRun {
    let noon = (Utc::now().date_naive() - Duration::days(days))
        .and_hms_opt(12, 0, 0)
        .unwrap()
        .and_utc();
    run.started_at = noon;
    run.ended_at = noon + Duration::seconds(5);
    for span in &mut run.spans {
        span.started_at = noon;
        span.ended_at = noon + Duration::seconds(1);
    }
    run
}

fn kv(key: &str, value: &str) -> OtlpKeyValue {
    OtlpKeyValue {
        key: key.to_string(),
        value: OtlpAnyValue {
            string_value: Some(value.to_string()),
            ..Default::default()
        },
    }
}

/// One trace, which becomes one run.
fn otlp_trace(agent: &str) -> OtlpExportTraceRequest {
    let now_ns = Utc::now().timestamp_nanos_opt().unwrap();
    OtlpExportTraceRequest {
        resource_spans: vec![OtlpResourceSpans {
            resource: Some(OtlpResource {
                attributes: vec![kv("service.name", agent), kv("service.namespace", "local")],
            }),
            scope_spans: vec![OtlpScopeSpans {
                scope: None,
                spans: vec![OtlpSpan {
                    trace_id: Uuid::new_v4().simple().to_string(),
                    span_id: "span-root".to_string(),
                    parent_span_id: None,
                    name: "gen_ai.chat".to_string(),
                    kind: None,
                    start_time_unix_nano: Some(json!(now_ns)),
                    end_time_unix_nano: Some(json!(now_ns + 500_000_000)),
                    attributes: vec![kv("gen_ai.operation.name", "chat")],
                    events: vec![],
                    status: Some(OtlpStatus {
                        code: Some(json!(1)),
                        message: None,
                    }),
                }],
            }],
        }],
    }
}

async fn get_json(client: &Client, url: String) -> Value {
    let resp = client.get(url).send().await.expect("GET");
    assert_eq!(resp.status(), StatusCode::OK);
    resp.json().await.expect("parse JSON")
}

async fn post_json(client: &Client, url: String, body: &Value) -> (StatusCode, Value) {
    let resp = client.post(url).json(body).send().await.expect("POST");
    let status = resp.status();
    (status, resp.json().await.unwrap_or(Value::Null))
}

async fn ingest(client: &Client, base_url: &str, run: &UnredactedRun) -> AnalyzedRun {
    let resp = client
        .post(format!("{base_url}/v1/runs"))
        .json(run)
        .send()
        .await
        .expect("POST /v1/runs");
    assert_eq!(resp.status(), StatusCode::CREATED);
    resp.json().await.expect("parse AnalyzedRun")
}

async fn stored_runs(client: &Client, base_url: &str) -> u64 {
    get_json(client, format!("{base_url}/v1/runs")).await["total"]
        .as_u64()
        .expect("total")
}

async fn audit_events(client: &Client, base_url: &str, action: &str) -> Vec<Value> {
    let audit = get_json(client, format!("{base_url}/v1/audit?limit=500")).await;
    assert_eq!(audit["chain_valid"], true);
    audit["events"]
        .as_array()
        .expect("events")
        .iter()
        .filter(|event| event["action"] == action)
        .cloned()
        .collect()
}

// ---------------------------------------------------------------------------------------
// Pause
// ---------------------------------------------------------------------------------------

#[tokio::test]
async fn a_pause_turns_away_every_way_a_run_can_arrive_and_counts_each_one() {
    let scratch = Scratch::new("pause");
    let pause_file = pause::pause_file_in(&scratch.path);
    let client = Client::new();

    let store = Arc::new(SqliteStore::in_memory().await.expect("sqlite"));
    let mut state = AppState::local(store.clone());
    state.capture_pause = CapturePause::at(&pause_file);
    let worker = state.ingest_queue.spawn_worker(state.clone());
    let srv = spawn_server(state).await;
    let base = srv.base_url.as_str();

    // A bundle another companion could send, made on a server that is not paused.
    let other_store = Arc::new(SqliteStore::in_memory().await.expect("sqlite"));
    let other = spawn_server(AppState::local(other_store)).await;
    let bundled = ingest(&client, &other.base_url, &clean_run("local", "synced-agent")).await;
    let batch = json!(SyncBatch {
        source_host_id: "laptop-b".to_string(),
        source_user_id: "alex".to_string(),
        department_id: "local".to_string(),
        bundles: vec![SyncBundle {
            analyzed: bundled,
            feedback: vec![],
        }],
    });

    // Not paused: the answer has exactly the agreed shape.
    let capture = get_json(&client, format!("{base}/v1/capture")).await;
    assert_eq!(
        capture,
        json!({
            "available": true, "paused": false, "paused_at": null, "until": null,
            "reason": null, "not_recorded_while_paused": 0
        })
    );
    let health = get_json(&client, format!("{base}/healthz")).await;
    assert_eq!(health["capture_paused"], false);
    assert_eq!(health["capture_paused_until"], Value::Null);
    assert_eq!(health["status"], "ok");
    assert_eq!(health["mode"], "local");

    // Pause for 30 minutes from the dashboard.
    let (status, paused) = post_json(
        &client,
        format!("{base}/v1/capture/pause"),
        &json!({ "for_minutes": 30, "reason": "customer demo" }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(paused["available"], true);
    assert_eq!(paused["paused"], true);
    assert_eq!(paused["reason"], "customer demo");
    assert_eq!(paused["not_recorded_while_paused"], 0);
    let paused_at = chrono::DateTime::parse_from_rfc3339(paused["paused_at"].as_str().unwrap()).unwrap();
    let until = chrono::DateTime::parse_from_rfc3339(paused["until"].as_str().unwrap()).unwrap();
    assert_eq!(until - paused_at, Duration::minutes(30));
    // It is the same switch the command line uses: the file is on disk.
    assert!(pause::read_pause(&pause_file, Utc::now()).is_paused());

    // Every way in answers with its usual success status, stores nothing and is counted.
    let (status, body) = post_json(
        &client,
        format!("{base}/v1/runs"),
        &json!(clean_run("local", "native-agent")),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(body["recorded"], false);
    assert_eq!(body["paused"], true);
    assert!(body["message"].as_str().unwrap().starts_with("Capture is paused"));

    let (status, body) = post_json(
        &client,
        format!("{base}/v1/runs?async=true"),
        &json!(clean_run("local", "native-agent")),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    assert_eq!(body["queued"], false);
    assert_eq!(body["recorded"], false);

    let (status, body) =
        post_json(&client, format!("{base}/v1/traces"), &json!(otlp_trace("otlp-agent"))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["accepted"], 0);
    assert_eq!(body["runs"], json!([]));
    assert_eq!(body["paused"], true);

    let (status, body) = post_json(
        &client,
        format!("{base}/v1/traces?async=true"),
        &json!(otlp_trace("otlp-agent")),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    assert_eq!(body["queued"], false);

    let (status, body) = post_json(&client, format!("{base}/v1/sync/batch"), &batch).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["synced"], 0);
    assert_eq!(body["recorded"], false);

    // Give a queue worker the chance to store something it should never have been given.
    tokio::time::sleep(StdDuration::from_millis(150)).await;
    assert_eq!(stored_runs(&client, base).await, 0, "nothing may be stored while paused");
    assert_eq!(store.storage_stats().await.unwrap().run_count, 0);

    let capture = get_json(&client, format!("{base}/v1/capture")).await;
    assert_eq!(capture["paused"], true);
    assert_eq!(capture["not_recorded_while_paused"], 5);
    let health = get_json(&client, format!("{base}/healthz")).await;
    assert_eq!(health["capture_paused"], true);
    assert_eq!(health["capture_paused_until"], paused["until"]);
    assert_eq!(health["capture_not_recorded_while_paused"], 5);
    assert_eq!(health["status"], "ok", "a pause is not an outage");
    assert_eq!(pause::not_recorded_count(&pause_file), 5);

    // Resume: the answer carries the count of the pause that just ended, then it is zero.
    let (status, resumed) =
        post_json(&client, format!("{base}/v1/capture/resume"), &Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(resumed["paused"], false);
    assert_eq!(resumed["paused_at"], Value::Null);
    assert_eq!(resumed["not_recorded_while_paused"], 5);
    assert!(!pause_file.exists());
    let capture = get_json(&client, format!("{base}/v1/capture")).await;
    assert_eq!(capture["paused"], false);
    assert_eq!(capture["not_recorded_while_paused"], 0);

    // Recording works again on every path.
    let recorded = ingest(&client, base, &clean_run("local", "native-agent")).await;
    assert_eq!(recorded.report.status, VerdictStatus::Healthy);
    let (status, body) =
        post_json(&client, format!("{base}/v1/traces"), &json!(otlp_trace("otlp-agent"))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["accepted"], 1);
    let (status, body) = post_json(&client, format!("{base}/v1/sync/batch"), &batch).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["synced"], 1);
    assert_eq!(stored_runs(&client, base).await, 3);

    // Both changes are in the audit trail, with who made them and what was missed.
    let paused_events = audit_events(&client, base, "capture.paused").await;
    assert_eq!(paused_events.len(), 1);
    assert_eq!(paused_events[0]["details"]["changed_from"], "dashboard");
    assert_eq!(paused_events[0]["details"]["reason"], "customer demo");
    let resumed_events = audit_events(&client, base, "capture.resumed").await;
    assert_eq!(resumed_events.len(), 1);
    assert_eq!(resumed_events[0]["details"]["not_recorded_while_paused"], 5);

    worker.abort();
}

#[tokio::test]
async fn the_dashboard_and_the_command_line_share_one_pause_switch() {
    let scratch = Scratch::new("pause-shared");
    let pause_file = pause::pause_file_in(&scratch.path);
    let client = Client::new();

    let store = Arc::new(SqliteStore::in_memory().await.expect("sqlite"));
    let mut state = AppState::local(store);
    state.capture_pause = CapturePause::at(&pause_file);
    let srv = spawn_server(state.clone()).await;
    let base = srv.base_url.as_str();

    // `failuremode pause --reason ...`: the companion sees it on the next request.
    let outcome = pause_capture(&pause_file, None, Some("load test".to_string()), Utc::now()).unwrap();
    assert!(outcome.paused);
    let capture = get_json(&client, format!("{base}/v1/capture")).await;
    assert_eq!(capture["paused"], true);
    assert_eq!(capture["until"], Value::Null, "paused until someone resumes it");
    assert_eq!(capture["reason"], "load test");

    let (status, body) =
        post_json(&client, format!("{base}/v1/runs"), &json!(clean_run("local", "a"))).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(body["recorded"], false);
    assert_eq!(stored_runs(&client, base).await, 0);

    // The companion wrote down a change it did not make itself when it was first asked,
    // and writes it down once.
    assert_eq!(notice_change_made_elsewhere(&state).await, None);
    let events = audit_events(&client, base, "capture.paused").await;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["details"]["changed_from"], "command line");
    assert_eq!(events[0]["actor"], "failuremode");

    // `failuremode resume` reports what the companion did not record.
    let resumed = resume_capture(&pause_file, Utc::now()).unwrap();
    assert!(resumed.was_paused);
    assert_eq!(resumed.not_recorded, 1);
    assert!(
        resumed.message.contains("1 run arrived while it was paused and was not recorded."),
        "{}",
        resumed.message
    );
    // Without anyone asking, the watcher notices on its next look.
    assert_eq!(notice_change_made_elsewhere(&state).await, Some("capture.resumed"));
    assert_eq!(notice_change_made_elsewhere(&state).await, None);
    assert_eq!(get_json(&client, format!("{base}/v1/capture")).await["paused"], false);
    let events = audit_events(&client, base, "capture.resumed").await;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["details"]["changed_from"], "command line");
    assert_eq!(events[0]["details"]["not_recorded_while_paused"], 1);
    ingest(&client, base, &clean_run("local", "a")).await;
    assert_eq!(stored_runs(&client, base).await, 1);

    // Paused from the dashboard, seen and ended by the command line.
    let (status, _) = post_json(&client, format!("{base}/v1/capture/pause"), &json!({})).await;
    assert_eq!(status, StatusCode::OK);
    match pause::read_pause(&pause_file, Utc::now()) {
        PauseReading::Paused(state) => assert_eq!(state.until, None),
        other => panic!("the command line should see the pause: {other:?}"),
    }
    assert!(resume_capture(&pause_file, Utc::now()).unwrap().was_paused);

    // A length nobody can act on is refused, and nothing is paused by it.
    for bad in [json!({ "for_minutes": 0 }), json!({ "for_minutes": "soon" }), json!({ "for_minutes": -5 })] {
        let (status, body) = post_json(&client, format!("{base}/v1/capture/pause"), &bad).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}: {body}");
    }
    assert_eq!(get_json(&client, format!("{base}/v1/capture")).await["paused"], false);

    // A pause whose time has passed is over without anyone doing anything.
    pause::write_pause(
        &pause_file,
        &pause::PauseState {
            paused_at: Utc::now() - Duration::hours(2),
            until: Some(Utc::now() - Duration::hours(1)),
            reason: None,
        },
    )
    .unwrap();
    assert_eq!(get_json(&client, format!("{base}/v1/capture")).await["paused"], false);
    ingest(&client, base, &clean_run("local", "a")).await;
    assert_eq!(stored_runs(&client, base).await, 2);
}

#[tokio::test]
async fn a_hub_has_no_pause_switch_and_keeps_recording() {
    let client = Client::new();
    let store = Arc::new(SqliteStore::in_memory().await.expect("hub sqlite"));
    let admin_key = "fm_live_hub_root_admin";
    bootstrap_api_keys(store.as_ref(), true, Some(admin_key), None, None, None)
        .await
        .expect("bootstrap admin key");
    let hub = spawn_server(AppState::server(store)).await;
    let base = hub.base_url.as_str();

    let resp = client
        .get(format!("{base}/v1/capture"))
        .bearer_auth(admin_key)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let capture: Value = resp.json().await.unwrap();
    assert_eq!(
        capture,
        json!({
            "available": false, "paused": false, "paused_at": null, "until": null,
            "reason": null, "not_recorded_while_paused": 0
        })
    );

    for path in ["/v1/capture/pause", "/v1/capture/resume"] {
        let resp = client
            .post(format!("{base}{path}"))
            .bearer_auth(admin_key)
            .json(&json!({ "for_minutes": 30 }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::CONFLICT, "{path}");
        let body = resp.text().await.unwrap();
        assert!(
            body.contains("Pausing is only available on the local companion"),
            "{path}: {body}"
        );
        // The switch needs a key like the rest of the hub.
        let resp = client.post(format!("{base}{path}")).send().await.unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED, "{path}");
    }

    let health = get_json(&client, format!("{base}/healthz")).await;
    assert_eq!(health["capture_paused"], false);
    assert_eq!(health["capture_paused_until"], Value::Null);

    let resp = client
        .post(format!("{base}/v1/runs"))
        .bearer_auth(admin_key)
        .json(&clean_run("sales", "hub-agent"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);
    let recorded: Value = resp.json().await.unwrap();
    assert!(recorded["report"]["status"].is_string(), "the hub records as always");
}

// ---------------------------------------------------------------------------------------
// Daily counts
// ---------------------------------------------------------------------------------------

async fn create_key(
    client: &Client,
    base_url: &str,
    admin_key: &str,
    name: &str,
    department: Option<&str>,
    scopes: &[&str],
) -> String {
    let mut body = json!({ "name": name, "scopes": scopes });
    if let Some(dept) = department {
        body["department_id"] = json!(dept);
    }
    let created: CreateApiKeyResponse = client
        .post(format!("{base_url}/v1/keys"))
        .bearer_auth(admin_key)
        .json(&body)
        .send()
        .await
        .expect("create key")
        .json()
        .await
        .expect("parse created key");
    created.plaintext_key
}

async fn daily(client: &Client, base_url: &str, key: &str, query: &str) -> DailyStatsResponse {
    let resp = client
        .get(format!("{base_url}/v1/stats/daily{query}"))
        .bearer_auth(key)
        .send()
        .await
        .expect("GET /v1/stats/daily");
    assert_eq!(resp.status(), StatusCode::OK, "{query}");
    resp.json().await.expect("parse daily stats")
}

#[tokio::test]
async fn daily_counts_have_one_entry_per_day_and_stay_inside_a_department() {
    let client = Client::new();
    let store = Arc::new(SqliteStore::in_memory().await.expect("hub sqlite"));
    let admin_key = "fm_live_hub_root_admin";
    bootstrap_api_keys(store.as_ref(), true, Some(admin_key), None, None, None)
        .await
        .expect("bootstrap admin key");
    let hub = spawn_server(AppState::server(store)).await;
    let base = hub.base_url.as_str();

    // sales/crm-agent: today 2 runs, 1 flagged; two days ago 1 flagged run.
    // sales/quote-agent: yesterday 1 healthy run.
    // ops/billing-agent: today 1 flagged run; 20 days ago 1 healthy run.
    let runs = vec![
        days_ago(clean_run("sales", "crm-agent"), 0),
        days_ago(truncated_run("sales", "crm-agent"), 0),
        days_ago(truncated_run("sales", "crm-agent"), 2),
        days_ago(clean_run("sales", "quote-agent"), 1),
        days_ago(truncated_run("ops", "billing-agent"), 0),
        days_ago(clean_run("ops", "billing-agent"), 20),
    ];
    for run in &runs {
        let resp = client
            .post(format!("{base}/v1/runs"))
            .bearer_auth(admin_key)
            .json(run)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::CREATED);
    }

    // Default: 14 days, oldest first, ending today (UTC), every array the same length.
    let stats = daily(&client, base, admin_key, "").await;
    let today = Utc::now().date_naive();
    assert_eq!(stats.days.len(), 14);
    assert_eq!(stats.days[13], today.to_string());
    assert_eq!(stats.days[0], (today - Duration::days(13)).to_string());
    assert!(stats.days.windows(2).all(|pair| pair[0] < pair[1]));
    for agent in &stats.agents {
        assert_eq!(agent.runs.len(), 14);
        assert_eq!(agent.flagged.len(), 14);
        assert_eq!(agent.verified.len(), 14);
        assert_eq!(agent.nothing_to_check.len(), 14);
    }
    assert_eq!(stats.totals.runs.len(), 14);
    assert_eq!(stats.totals.flagged.len(), 14);
    assert_eq!(stats.totals.verified.len(), 14);
    assert_eq!(stats.totals.nothing_to_check.len(), 14);
    // Every clean run here had an outside tool result checked, so each day's runs are its
    // flagged runs plus its verified ones.
    for day in 0..14 {
        assert_eq!(
            stats.totals.runs[day],
            stats.totals.flagged[day] + stats.totals.verified[day],
            "day {day}"
        );
        assert_eq!(stats.totals.nothing_to_check[day], 0, "day {day}");
    }

    let line = |stats: &DailyStatsResponse, department: &str, agent: &str| {
        stats
            .agents
            .iter()
            .find(|a| a.department_id == department && a.agent_id == agent)
            .unwrap_or_else(|| panic!("{department}/{agent} missing"))
            .clone()
    };
    assert_eq!(stats.agents.len(), 3);
    let crm = line(&stats, "sales", "crm-agent");
    assert_eq!(crm.runs[11..], [1, 0, 2]);
    assert_eq!(crm.flagged[11..], [1, 0, 1]);
    assert_eq!(crm.runs[..11].iter().sum::<u64>(), 0);
    let quote = line(&stats, "sales", "quote-agent");
    assert_eq!(quote.runs[11..], [0, 1, 0]);
    assert_eq!(quote.flagged.iter().sum::<u64>(), 0);
    // The run from 20 days ago is outside 14 days.
    let billing = line(&stats, "ops", "billing-agent");
    assert_eq!(billing.runs.iter().sum::<u64>(), 1);
    assert_eq!(billing.flagged[13], 1);
    assert_eq!(stats.totals.runs[11..], [1, 1, 3]);
    assert_eq!(stats.totals.flagged[11..], [1, 0, 2]);

    // `days` is honoured, and kept between 1 and 90.
    let three = daily(&client, base, admin_key, "?days=3").await;
    assert_eq!(three.days.len(), 3);
    assert_eq!(three.totals.runs, vec![1, 1, 3]);
    let wide = daily(&client, base, admin_key, "?days=30").await;
    assert_eq!(wide.days.len(), 30);
    assert_eq!(line(&wide, "ops", "billing-agent").runs[9], 1, "20 days ago");
    assert_eq!(wide.totals.runs.iter().sum::<u64>(), 6);
    assert_eq!(daily(&client, base, admin_key, "?days=500").await.days.len(), 90);
    let one = daily(&client, base, admin_key, "?days=0").await;
    assert_eq!(one.days, vec![today.to_string()]);
    assert_eq!(one.totals.runs, vec![3]);

    // A fleet-wide key may narrow to one department.
    let ops_only = daily(&client, base, admin_key, "?department_id=ops").await;
    assert_eq!(ops_only.agents.len(), 1);
    assert_eq!(ops_only.agents[0].department_id, "ops");
    assert_eq!(ops_only.totals.runs[13], 1);

    // A key tied to sales sees sales only, whatever it asks for.
    let sales_key = create_key(&client, base, admin_key, "sales-op", Some("sales"), &["operator"]).await;
    for query in ["", "?department_id=ops", "?days=30&department_id=ops"] {
        let scoped = daily(&client, base, &sales_key, query).await;
        assert!(!scoped.agents.is_empty(), "{query}");
        assert!(
            scoped.agents.iter().all(|a| a.department_id == "sales"),
            "{query}: {:?}",
            scoped.agents
        );
        assert_eq!(scoped.totals.runs.iter().sum::<u64>(), 4, "{query}");
        assert_eq!(scoped.totals.flagged.iter().sum::<u64>(), 2, "{query}");
    }

    // A key that may only send runs cannot read counts, and no key means no answer.
    let ingest_key = create_key(&client, base, admin_key, "sender", Some("sales"), &["ingest"]).await;
    let resp = client
        .get(format!("{base}/v1/stats/daily"))
        .bearer_auth(&ingest_key)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    let resp = client.get(format!("{base}/v1/stats/daily")).send().await.unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn daily_counts_cover_every_stored_run_not_just_the_newest_page() {
    let client = Client::new();
    let store = Arc::new(SqliteStore::in_memory().await.expect("sqlite"));
    let srv = spawn_server(AppState::local(store)).await;
    let base = srv.base_url.as_str();

    // More runs than one page of the run list holds.
    for _ in 0..130 {
        ingest(&client, base, &clean_run("local", "busy-agent")).await;
    }
    let stats: DailyStatsResponse =
        serde_json::from_value(get_json(&client, format!("{base}/v1/stats/daily?days=2")).await).unwrap();
    assert_eq!(stats.days.len(), 2);
    assert_eq!(stats.totals.runs.iter().sum::<u64>(), 130);
    assert_eq!(stats.agents.len(), 1);
    assert_eq!(stats.agents[0].agent_id, "busy-agent");
    assert_eq!(stats.agents[0].flagged.iter().sum::<u64>(), 0);

    // An empty store still answers with every day and zeros.
    let empty_store = Arc::new(SqliteStore::in_memory().await.expect("sqlite"));
    let empty = spawn_server(AppState::local(empty_store)).await;
    let stats = get_json(&client, format!("{}/v1/stats/daily?days=3", empty.base_url)).await;
    assert_eq!(stats["days"].as_array().unwrap().len(), 3);
    assert_eq!(stats["agents"], json!([]));
    assert_eq!(
        stats["totals"],
        json!({
            "runs": [0, 0, 0],
            "flagged": [0, 0, 0],
            "verified": [0, 0, 0],
            "nothing_to_check": [0, 0, 0],
        })
    );
}

// ---------------------------------------------------------------------------------------
// One Linear ticket per failure
// ---------------------------------------------------------------------------------------

/// A stand-in for Linear that counts what it is asked to create.
#[derive(Clone)]
struct FakeLinear {
    url: String,
    created: Arc<Mutex<Vec<Value>>>,
}

impl FakeLinear {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind linear");
        let fake = FakeLinear {
            url: format!("http://{}/graphql", listener.local_addr().unwrap()),
            created: Arc::new(Mutex::new(Vec::new())),
        };
        let created = Arc::clone(&fake.created);
        let router = axum::Router::new().route(
            "/graphql",
            axum::routing::post(move |axum::Json(body): axum::Json<Value>| {
                let created = Arc::clone(&created);
                async move {
                    // Slow enough that an escalation can arrive while a ticket is being made.
                    tokio::time::sleep(StdDuration::from_millis(60)).await;
                    let number = {
                        let mut created = created.lock().unwrap();
                        created.push(body["variables"]["input"].clone());
                        100 + created.len()
                    };
                    axum::Json(json!({
                        "data": { "issueCreate": { "success": true, "issue": {
                            "id": format!("lin-id-{number}"),
                            "identifier": format!("ENG-{number}"),
                            "url": format!("https://linear.example.com/ENG-{number}"),
                            "title": body["variables"]["input"]["title"]
                        }}}
                    }))
                }
            }),
        );
        tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        fake
    }

    fn tickets(&self) -> usize {
        self.created.lock().unwrap().len()
    }

    async fn wait_for_tickets(&self, count: usize) {
        for _ in 0..150 {
            if self.tickets() >= count {
                return;
            }
            tokio::time::sleep(StdDuration::from_millis(20)).await;
        }
    }
}

async fn escalate(client: &Client, base_url: &str, run_id: Uuid, note: &str) -> Value {
    let (status, body) = post_json(
        client,
        format!("{base_url}/v1/runs/{run_id}/feedback"),
        &json!({ "kind": "escalate_to_engineering", "note": note, "actor": "alex" }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    body
}

fn linear_channel(outcome: &Value) -> Value {
    outcome["notification"]["channels"]
        .as_array()
        .expect("channels")
        .iter()
        .find(|c| c["channel"] == "linear")
        .cloned()
        .unwrap_or(Value::Null)
}

#[tokio::test]
async fn one_failure_gets_one_linear_ticket_however_it_reaches_engineering() {
    let client = Client::new();
    let linear = FakeLinear::start().await;

    let store = Arc::new(SqliteStore::in_memory().await.expect("sqlite"));
    let mut state = AppState::local(store);
    state.webhook_config.linear_endpoint = Some(linear.url.clone());
    let srv = spawn_server(state).await;
    let base = srv.base_url.as_str();

    client
        .put(format!("{base}/v1/settings"))
        .json(&json!({
            "linear_api_key": "lin_api_secret_test_key_123456",
            "linear_team_id": "team-eng-1",
            "linear_auto_create": true,
        }))
        .send()
        .await
        .unwrap();

    // A new silent failure opens a ticket by itself, and says so in the audit trail.
    let failing = ingest(&client, base, &truncated_run("local", "crm-agent")).await;
    assert_eq!(failing.report.status, VerdictStatus::SilentFailure);
    linear.wait_for_tickets(1).await;
    assert_eq!(linear.tickets(), 1);
    let mut records = Vec::new();
    for _ in 0..100 {
        records = audit_events(&client, base, "issue.linear_created").await;
        if !records.is_empty() {
            break;
        }
        tokio::time::sleep(StdDuration::from_millis(20)).await;
    }
    assert_eq!(records.len(), 1, "the ticket is recorded");
    let inbox = get_json(&client, format!("{base}/v1/issues")).await;
    let fingerprint = inbox["issues"][0]["fingerprint"].as_str().unwrap().to_string();
    assert_eq!(records[0]["resource_id"], fingerprint.as_str());
    assert_eq!(records[0]["details"]["created_for"], "new_issue");
    assert_eq!(records[0]["details"]["linear_identifier"], "ENG-101");
    assert!(!records[0].to_string().contains("lin_api_secret_test_key_123456"));

    // A person sends the same run to Engineering: no second ticket. The person is told the
    // issue already has one, and that counts as Engineering having been told.
    let outcome = escalate(&client, base, failing.run.id, "Expected 900 rows").await;
    assert_eq!(
        linear_channel(&outcome),
        json!({ "channel": "linear", "delivered": true, "detail": "Already has a ticket (ENG-101)" })
    );
    assert_eq!(outcome["notification"]["summary"], "delivered");
    tokio::time::sleep(StdDuration::from_millis(150)).await;
    assert_eq!(linear.tickets(), 1, "one failure, one ticket");

    // A run FailureMode called healthy never had a ticket. A person's report opens one.
    let healthy = ingest(&client, base, &clean_run("local", "renewal-agent")).await;
    assert_eq!(healthy.report.status, VerdictStatus::Healthy);
    tokio::time::sleep(StdDuration::from_millis(100)).await;
    assert_eq!(linear.tickets(), 1, "a healthy run opens no ticket by itself");
    let outcome = escalate(&client, base, healthy.run.id, "Two renewals are missing").await;
    assert_eq!(
        linear_channel(&outcome),
        json!({ "channel": "linear", "delivered": true, "detail": "Created ENG-102" })
    );
    assert_eq!(linear.tickets(), 2);
    let records = audit_events(&client, base, "issue.linear_created").await;
    assert_eq!(records.len(), 2);
    let reported = fm_server::inbox::operator_reported_fingerprint("local", "renewal-agent");
    let record = records
        .iter()
        .find(|r| r["resource_id"] == reported.as_str())
        .expect("the escalation ticket is recorded against the reported issue");
    assert_eq!(record["details"]["created_for"], "escalation");
    assert_eq!(record["details"]["linear_identifier"], "ENG-102");

    // An escalation that arrives while the automatic ticket is still being made waits for
    // it instead of making its own.
    let mut expected = linear.tickets();
    for agent in ["agent-a", "agent-b", "agent-c", "agent-d"] {
        let run = ingest(&client, base, &truncated_run("local", agent)).await;
        let outcome = escalate(&client, base, run.run.id, "Short list").await;
        expected += 1;
        let channel = linear_channel(&outcome);
        assert_eq!(channel["delivered"], true, "{agent}: {outcome}");
        assert!(
            channel["detail"].as_str().unwrap().starts_with("Already has a ticket (ENG-"),
            "{agent}: {channel}"
        );
        linear.wait_for_tickets(expected).await;
    }
    tokio::time::sleep(StdDuration::from_millis(200)).await;
    assert_eq!(linear.tickets(), expected, "four more failures, four more tickets");
    assert_eq!(
        audit_events(&client, base, "issue.linear_created").await.len(),
        expected
    );
}

#[tokio::test]
async fn with_automatic_linear_tickets_off_an_escalation_opens_none() {
    let client = Client::new();
    let linear = FakeLinear::start().await;
    let store = Arc::new(SqliteStore::in_memory().await.expect("sqlite"));
    let mut state = AppState::local(store);
    state.webhook_config.linear_endpoint = Some(linear.url.clone());
    let srv = spawn_server(state).await;
    let base = srv.base_url.as_str();

    client
        .put(format!("{base}/v1/settings"))
        .json(&json!({
            "linear_api_key": "lin_api_secret_test_key_123456",
            "linear_team_id": "team-eng-1",
            "linear_auto_create": false,
        }))
        .send()
        .await
        .unwrap();

    let failing = ingest(&client, base, &truncated_run("local", "crm-agent")).await;
    let outcome = escalate(&client, base, failing.run.id, "Expected 900 rows").await;
    assert_eq!(linear_channel(&outcome), Value::Null);
    tokio::time::sleep(StdDuration::from_millis(150)).await;
    assert_eq!(linear.tickets(), 0);
    assert!(audit_events(&client, base, "issue.linear_created").await.is_empty());
}

// ---------------------------------------------------------------------------------------
// The update check
// ---------------------------------------------------------------------------------------

/// A stand-in for the release list. Each path answers one way.
struct FakeReleases {
    base_url: String,
    asked: Arc<AtomicU16>,
}

impl FakeReleases {
    async fn start() -> Self {
        use axum::http::{HeaderMap, HeaderValue, StatusCode as Code};
        use axum::routing::get;

        fn release(tag: &str, prerelease: bool) -> Value {
            let asset = |name: &str| {
                json!({
                    "name": name,
                    "browser_download_url":
                        format!("https://downloads.example.com/{tag}/{name}")
                })
            };
            json!({
                "tag_name": tag,
                "prerelease": prerelease,
                "html_url": format!("https://downloads.example.com/releases/{tag}"),
                "assets": [
                    asset("failuremode-aarch64-apple-darwin.tar.gz"),
                    asset("failuremode-x86_64-apple-darwin.tar.gz"),
                    asset("failuremode-x86_64-unknown-linux-gnu.tar.gz"),
                    asset("failuremode-aarch64-unknown-linux-gnu.tar.gz"),
                    asset("SHA256SUMS"),
                    asset("install.sh"),
                ]
            })
        }

        let asked = Arc::new(AtomicU16::new(0));
        let counter = Arc::clone(&asked);
        let same = format!("v{}", env!("CARGO_PKG_VERSION"));
        let router = axum::Router::new()
            .route("/newer", get(|| async { axum::Json(release("v99.0.0", false)) }))
            .route("/same", get(move || async move { axum::Json(release(&same, false)) }))
            .route("/older", get(|| async { axum::Json(release("v0.0.1", false)) }))
            .route("/pre", get(|| async { axum::Json(release("v99.0.0-rc.1", true)) }))
            .route(
                "/none",
                get(|| async { (Code::NOT_FOUND, axum::Json(json!({ "message": "Not Found" }))) }),
            )
            .route(
                "/private",
                get(|| async { (Code::FORBIDDEN, axum::Json(json!({ "message": "Forbidden" }))) }),
            )
            .route(
                "/limited",
                get(|| async {
                    let mut headers = HeaderMap::new();
                    headers.insert("x-ratelimit-remaining", HeaderValue::from_static("0"));
                    headers.insert("retry-after", HeaderValue::from_static("720"));
                    (
                        Code::FORBIDDEN,
                        headers,
                        axum::Json(json!({ "message": "API rate limit exceeded" })),
                    )
                }),
            )
            .route("/broken", get(|| async { (Code::INTERNAL_SERVER_ERROR, "boom") }))
            .route("/garbled", get(|| async { "<html>not a release</html>" }))
            .route("/nameless", get(|| async { axum::Json(json!({ "tag_name": "nightly" })) }))
            .layer(axum::middleware::from_fn(
                move |req: axum::extract::Request, next: axum::middleware::Next| {
                    let counter = Arc::clone(&counter);
                    async move {
                        counter.fetch_add(1, Ordering::SeqCst);
                        next.run(req).await
                    }
                },
            ));
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind releases");
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        Self { base_url, asked }
    }

    async fn check(&self, path: &str) -> UpdateCheck {
        check_for_update_from(
            env!("CARGO_PKG_VERSION"),
            &format!("{}{path}", self.base_url),
            StdDuration::from_secs(5),
        )
        .await
    }
}

fn could_not(check: &UpdateCheck) -> CheckFailure {
    match check {
        UpdateCheck::CouldNotCheck { failure, .. } => failure.clone(),
        other => panic!("expected a check that could not be done, got {other:?}"),
    }
}

#[tokio::test]
async fn the_update_check_finds_a_newer_release() {
    let releases = FakeReleases::start().await;
    let check = releases.check("/newer").await;
    assert!(check.was_checked());
    let UpdateCheck::UpdateAvailable(found) = &check else {
        panic!("expected an update, got {check:?}");
    };
    assert_eq!(found.latest_version, "99.0.0");
    assert_eq!(found.current_version, env!("CARGO_PKG_VERSION"));

    let lines = check.lines();
    assert_eq!(lines[0], format!("Current version: v{}", env!("CARGO_PKG_VERSION")));
    assert_eq!(lines[1], "Latest release:  v99.0.0");
    assert_eq!(lines[2], "An update is available.");
    assert!(lines[3].starts_with("Download: https://downloads.example.com/"), "{lines:?}");
    // The download offered is the program for this computer, never the checksum or installer.
    if let Some(asset) = &found.asset_url {
        assert!(asset.ends_with(".tar.gz"), "{asset}");
        assert!(asset.contains("/failuremode-"), "{asset}");
    }
    assert!(!lines.join("\n").contains("up to date"));
}

#[tokio::test]
async fn the_update_check_says_up_to_date_only_after_reading_a_release() {
    let releases = FakeReleases::start().await;

    let same = releases.check("/same").await;
    assert!(matches!(same, UpdateCheck::UpToDate(_)), "{same:?}");
    assert_eq!(
        same.lines(),
        vec![
            format!("Current version: v{}", env!("CARGO_PKG_VERSION")),
            format!("Latest release:  v{}", env!("CARGO_PKG_VERSION")),
            "FailureMode is up to date.".to_string(),
        ]
    );
    assert_eq!(releases.asked.load(Ordering::SeqCst), 1, "it really asked");

    // A build newer than the latest release has nothing to update to.
    let older = releases.check("/older").await;
    assert!(matches!(older, UpdateCheck::NewerThanRelease(_)), "{older:?}");
    assert_eq!(
        older.lines().last().unwrap(),
        "This copy is newer than the latest release. Nothing to update."
    );

    // A pre-release is not offered to a stable version.
    let pre = check_for_update_from("0.1.0", &format!("{}/pre", releases.base_url), StdDuration::from_secs(5)).await;
    assert!(matches!(pre, UpdateCheck::OnlyPreReleaseIsNewer(_)), "{pre:?}");
    assert!(pre.was_checked());
    assert_eq!(
        pre.lines().last().unwrap(),
        "The newest release is a pre-release, so it is not offered as an update. FailureMode is up to date."
    );
    // Someone already on a pre-release is offered the next one.
    let pre_to_pre =
        check_for_update_from("99.0.0-rc.0", &format!("{}/pre", releases.base_url), StdDuration::from_secs(5)).await;
    assert!(matches!(pre_to_pre, UpdateCheck::UpdateAvailable(_)), "{pre_to_pre:?}");
}

#[tokio::test]
async fn the_update_check_with_no_release_says_it_could_not_check() {
    let releases = FakeReleases::start().await;

    let none = releases.check("/none").await;
    assert!(!none.was_checked());
    assert_eq!(could_not(&none), CheckFailure::NoReleaseFound);
    assert_eq!(
        none.lines(),
        vec![
            format!("Current version: v{}", env!("CARGO_PKG_VERSION")),
            "FailureMode could not check for updates: no public release was found (none has been published yet, or the release list is private).".to_string(),
        ]
    );

    let private = releases.check("/private").await;
    assert_eq!(could_not(&private), CheckFailure::Private { http_status: 403 });
    assert_eq!(
        private.lines().last().unwrap(),
        "FailureMode could not check for updates: the release list is private or needs a sign-in (the server answered HTTP 403)."
    );

    let limited = releases.check("/limited").await;
    assert_eq!(
        could_not(&limited),
        CheckFailure::RateLimited { try_again_in_minutes: Some(12) }
    );
    assert_eq!(
        limited.lines().last().unwrap(),
        "FailureMode could not check for updates: GitHub is limiting requests from this network, so try again in about 12 minutes."
    );

    let broken = releases.check("/broken").await;
    assert_eq!(could_not(&broken), CheckFailure::ServerError { http_status: 500 });
    for path in ["/garbled", "/nameless"] {
        let unreadable = releases.check(path).await;
        assert_eq!(could_not(&unreadable), CheckFailure::Unreadable, "{path}");
    }

    // None of them may claim anything about being up to date, or dump an error chain.
    for check in [none, private, limited, broken] {
        let text = check.lines().join("\n");
        assert!(!text.contains("up to date"), "{text}");
        assert!(!text.contains("Caused by"), "{text}");
        assert_eq!(check.lines().len(), 2, "{text}");
    }
}

#[tokio::test]
async fn the_update_check_with_no_network_says_it_could_not_check() {
    // An address on this machine where nothing is listening.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/releases/latest", listener.local_addr().unwrap());
    drop(listener);

    let check = check_for_update_from(env!("CARGO_PKG_VERSION"), &url, StdDuration::from_secs(3)).await;
    assert!(!check.was_checked());
    assert_eq!(
        could_not(&check),
        CheckFailure::Network { reason: "no connection could be made".to_string() }
    );
    assert_eq!(
        check.lines().last().unwrap(),
        "FailureMode could not check for updates: the release server could not be reached (no connection could be made)."
    );

    // A server that never answers.
    let silent = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/releases/latest", silent.local_addr().unwrap());
    let hold = tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((socket, _)) = silent.accept().await {
            held.push(socket);
        }
    });
    let check = check_for_update_from(env!("CARGO_PKG_VERSION"), &url, StdDuration::from_millis(300)).await;
    hold.abort();
    assert_eq!(
        could_not(&check),
        CheckFailure::Network { reason: "it did not answer in time".to_string() }
    );
}

/// Runs the built `failuremode` program with a scratch home and no FailureMode settings
/// from the surrounding environment.
async fn run_program(home: &Path, args: &[&str]) -> (Option<i32>, String, String) {
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_failuremode"));
    for (key, _) in std::env::vars() {
        if key.starts_with("FAILUREMODE_")
            || key.starts_with("FM_")
            || key == "CLAUDE_CONFIG_DIR"
        {
            command.env_remove(key);
        }
    }
    let output = command
        .args(args)
        .env("HOME", home)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .await
        .expect("run failuremode");
    (
        output.status.code(),
        String::from_utf8_lossy(&output.stdout).to_string(),
        String::from_utf8_lossy(&output.stderr).to_string(),
    )
}

#[tokio::test(flavor = "multi_thread")]
async fn the_update_command_exits_with_a_failure_when_it_could_not_check() {
    let home = Scratch::new("update-home");
    let releases = FakeReleases::start().await;
    let url = |path: &str| format!("{}{path}", releases.base_url);

    let (code, out, err) =
        run_program(&home.path, &["update", "--releases-url", &url("/same")]).await;
    assert_eq!(code, Some(0), "{out}{err}");
    assert!(out.ends_with("FailureMode is up to date.\n"), "{out}");

    let (code, out, err) =
        run_program(&home.path, &["update", "--releases-url", &url("/newer")]).await;
    assert_eq!(code, Some(0), "{out}{err}");
    assert!(out.contains("An update is available.\nDownload: https://downloads.example.com/"), "{out}");

    let (code, out, err) =
        run_program(&home.path, &["update", "--releases-url", &url("/none")]).await;
    assert_eq!(code, Some(1), "{out}{err}");
    assert!(
        out.ends_with("FailureMode could not check for updates: no public release was found (none has been published yet, or the release list is private).\n"),
        "{out}"
    );
    assert!(!out.contains("up to date"), "{out}");
    assert!(!format!("{out}{err}").contains("Caused by"), "{out}{err}");
    assert!(!format!("{out}{err}").contains("Error:"), "{out}{err}");

    // The hidden environment variable does the same as the flag.
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_failuremode"));
    for (key, _) in std::env::vars() {
        if key.starts_with("FAILUREMODE_")
            || key.starts_with("FM_")
            || key == "CLAUDE_CONFIG_DIR"
        {
            command.env_remove(key);
        }
    }
    let output = command
        .args(["update", "--check"])
        .env("HOME", &home.path)
        .env("FAILUREMODE_RELEASES_URL", url("/limited"))
        .stdin(Stdio::null())
        .output()
        .await
        .expect("run failuremode");
    assert_eq!(output.status.code(), Some(1));
    let out = String::from_utf8_lossy(&output.stdout);
    assert!(out.contains("GitHub is limiting requests from this network"), "{out}");
}
