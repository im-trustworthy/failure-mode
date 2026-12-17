//! The second look: a model attached in the dashboard that reads the runs the rules flagged.
//!
//! It can move a Silent failure down to Needs review when it reads the run and finds nothing
//! hidden. It can never mark a run Verified, and a flag stays when the model is unsure, finds
//! a problem itself, or cannot be reached.

use std::sync::{Arc, Mutex};

use chrono::{Duration, Utc};
use fm_core::{
    AnalyzedRun, PublicIntegrationSettings, RunIdentity, Span, SpanKind, SpanStatus, UnredactedRun,
    VerdictStatus,
};
use fm_server::{build_router, AppState};
use fm_store::SqliteStore;
use reqwest::{Client, StatusCode};
use serde_json::{json, Map, Value};
use tokio::net::TcpListener;

async fn spawn_server(state: AppState) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let router = build_router(state);
    tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            router.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await;
    });
    format!("http://{addr}")
}

/// A stand-in for an OpenAI-compatible model: it answers every request with `verdict` and
/// keeps what it was sent.
async fn spawn_model(verdict: Value) -> (String, Arc<Mutex<Vec<String>>>) {
    let asked = Arc::new(Mutex::new(Vec::new()));
    let seen = asked.clone();
    let reply = json!({ "choices": [{ "message": { "role": "assistant", "content": verdict.to_string() } }] });
    let app = axum::Router::new().route(
        "/v1/chat/completions",
        axum::routing::post(move |body: String| {
            let seen = seen.clone();
            let reply = reply.clone();
            async move {
                seen.lock().unwrap().push(body);
                axum::Json(reply)
            }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}/v1"), asked)
}

fn model_verdict(status: &str, confidence: f64, summary: &str) -> Value {
    json!({
        "status": status,
        "failure_codes": [],
        "confidence": confidence,
        "operator_summary": summary,
        "engineering_diagnosis": summary,
        "offending_span_ids": [],
    })
}

/// A run the rules flag: the tracker says there are more pages, the agent read one and
/// passed its five rows on as the whole list.
fn flagged_run(agent: &str) -> UnredactedRun {
    let start = Utc::now() - Duration::seconds(30);
    let mut attributes = Map::new();
    attributes.insert("gen_ai.tool.name".to_string(), json!("mcp__tracker__list_issues"));
    let rows: Vec<Value> = (0..5).map(|i| json!({ "id": i, "title": format!("issue {i}") })).collect();
    let mut run = UnredactedRun::new(RunIdentity::local("ops", "sam", agent));
    run.started_at = start;
    run.ended_at = start + Duration::seconds(20);
    run.spans = vec![Span {
        id: "s0".to_string(),
        parent_id: None,
        name: "tool.mcp__tracker__list_issues".to_string(),
        kind: SpanKind::Tool,
        started_at: start,
        ended_at: start + Duration::seconds(1),
        status: SpanStatus::Ok,
        input: Some(json!({ "team": "core" })),
        output: Some(json!({ "items": rows, "has_more": true, "next_cursor": "c_5" })),
        attributes,
        error: None,
    }];
    run.final_output = json!("These are all the open issues in the tracker.");
    run
}

async fn post_run(client: &Client, base: &str, run: &UnredactedRun) -> AnalyzedRun {
    let resp = client.post(format!("{base}/v1/runs")).json(run).send().await.expect("post run");
    assert_eq!(resp.status(), StatusCode::CREATED);
    resp.json().await.expect("analyzed run")
}

async fn attach(client: &Client, base: &str, model_url: &str, extra: Value) -> PublicIntegrationSettings {
    let mut body = json!({
        "second_look_enabled": true,
        "second_look_provider": "openai",
        "second_look_model": "test-model",
        "second_look_url": model_url,
        "second_look_api_key": "sk-test-second-look-key-000000",
    });
    for (k, v) in extra.as_object().cloned().unwrap_or_default() {
        body[k] = v;
    }
    let resp = client.put(format!("{base}/v1/settings")).json(&body).send().await.expect("save");
    assert_eq!(resp.status(), StatusCode::OK);
    resp.json().await.expect("settings")
}

#[tokio::test]
async fn a_second_look_that_finds_nothing_hidden_sends_the_flag_to_a_person() {
    let store = Arc::new(SqliteStore::in_memory().await.expect("sqlite"));
    let base = spawn_server(AppState::local(store)).await;
    let client = Client::new();

    // Off, which is how it starts: the rules decide alone.
    let before = post_run(&client, &base, &flagged_run("tracker-agent")).await;
    assert_eq!(before.report.status, VerdictStatus::SilentFailure);

    let (model_url, asked) = spawn_model(model_verdict(
        "healthy",
        0.9,
        "The agent was asked for a sample of issues, and its answer only lists the five it read.",
    ))
    .await;
    let saved = attach(&client, &base, &model_url, json!({})).await;
    assert!(saved.second_look_enabled);
    assert!(saved.second_look_key_configured);
    assert_eq!(saved.second_look_provider.as_deref(), Some("openai"));
    assert!(!serde_json::to_string(&saved).unwrap().contains("sk-test-second-look"), "the key is never sent back");

    let after = post_run(&client, &base, &flagged_run("tracker-agent")).await;
    // Needs review, with both sides of the disagreement in plain words. Never Verified.
    assert_eq!(after.report.status, VerdictStatus::Caveat);
    let what = &after.report.operator.what_happened;
    assert!(what.starts_with("The rules flagged this run. "), "{what}");
    assert!(!what.contains("pagination"), "the rules' side is in plain words: {what}");
    assert!(what.contains("A second review by test-model read the run and found no hidden failure: The agent was asked for a sample"), "{what}");
    assert!(what.ends_with("The two disagree, so check that part yourself."), "{what}");
    let finding = &after.tier1.findings[0];
    assert_eq!(finding.evidence["second_look"]["flag_before"], json!("silent_failure"));
    assert_eq!(finding.evidence["needs_review"], json!(true));

    // The model was asked as a second look, and was sent the scrubbed run only.
    let prompts = asked.lock().unwrap().clone();
    assert_eq!(prompts.len(), 1, "one flagged run, one question");
    assert!(prompts[0].contains("## Second look"));

    // The health answer names the model in effect.
    let health: Value = client.get(format!("{base}/healthz")).send().await.unwrap().json().await.unwrap();
    assert_eq!(health["critic_model"], json!("test-model"));
}

#[tokio::test]
async fn a_flag_stays_when_the_model_agrees_is_unsure_or_cannot_be_reached() {
    let client = Client::new();
    for (verdict, why) in [
        (model_verdict("silent_failure", 0.9, "The list was cut short and passed on as complete."), "the model agrees"),
        (model_verdict("caveat", 0.9, "Hard to say."), "the model cannot tell"),
        (model_verdict("healthy", 0.4, "Probably fine."), "the model is not sure enough"),
    ] {
        let store = Arc::new(SqliteStore::in_memory().await.expect("sqlite"));
        let base = spawn_server(AppState::local(store)).await;
        let (model_url, _) = spawn_model(verdict).await;
        attach(&client, &base, &model_url, json!({})).await;
        let run = post_run(&client, &base, &flagged_run("tracker-agent")).await;
        assert_eq!(run.report.status, VerdictStatus::SilentFailure, "{why}");
    }

    // An address nothing answers on: the flag stays and the problem is reported.
    let dead = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let dead_url = format!("http://{}/v1", dead.local_addr().unwrap());
    drop(dead);
    let store = Arc::new(SqliteStore::in_memory().await.expect("sqlite"));
    let base = spawn_server(AppState::local(store)).await;
    attach(&client, &base, &dead_url, json!({})).await;
    let run = post_run(&client, &base, &flagged_run("tracker-agent")).await;
    assert_eq!(run.report.status, VerdictStatus::SilentFailure);
    let health: Value = client.get(format!("{base}/healthz")).send().await.unwrap().json().await.unwrap();
    assert!(health["system_problem_count"].as_u64().unwrap() >= 1);
}

#[tokio::test]
async fn a_clean_run_is_read_only_when_every_run_is_chosen() {
    let client = Client::new();
    let mut clean = UnredactedRun::new(RunIdentity::local("ops", "sam", "quiet-agent"));
    clean.final_output = json!("Done.");

    let store = Arc::new(SqliteStore::in_memory().await.expect("sqlite"));
    let base = spawn_server(AppState::local(store)).await;
    let (model_url, asked) = spawn_model(model_verdict("healthy", 0.9, "Nothing wrong.")).await;
    attach(&client, &base, &model_url, json!({})).await;
    let run = post_run(&client, &base, &clean).await;
    assert_eq!(run.report.status, VerdictStatus::Healthy);
    assert_eq!(asked.lock().unwrap().len(), 0, "flagged runs only is the default");

    attach(&client, &base, &model_url, json!({ "second_look_every_run": true })).await;
    let mut again = clean.clone();
    again.id = uuid::Uuid::new_v4();
    let run = post_run(&client, &base, &again).await;
    assert_eq!(run.report.status, VerdictStatus::Healthy);
    assert_eq!(asked.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn the_switch_needs_a_provider_and_a_key_and_can_be_turned_off() {
    let store = Arc::new(SqliteStore::in_memory().await.expect("sqlite"));
    let base = spawn_server(AppState::local(store)).await;
    let client = Client::new();

    let initial: PublicIntegrationSettings =
        client.get(format!("{base}/v1/settings")).send().await.unwrap().json().await.unwrap();
    assert!(!initial.second_look_enabled, "off until someone switches it on");
    assert!(!initial.second_look_set_at_start);

    let no_key = client
        .put(format!("{base}/v1/settings"))
        .json(&json!({ "second_look_enabled": true, "second_look_provider": "anthropic" }))
        .send()
        .await
        .unwrap();
    assert_eq!(no_key.status(), StatusCode::BAD_REQUEST);
    let unknown = client
        .put(format!("{base}/v1/settings"))
        .json(&json!({ "second_look_provider": "somebody-else" }))
        .send()
        .await
        .unwrap();
    assert_eq!(unknown.status(), StatusCode::BAD_REQUEST);

    let (model_url, asked) = spawn_model(model_verdict("healthy", 0.9, "Nothing hidden.")).await;
    attach(&client, &base, &model_url, json!({})).await;
    let off: PublicIntegrationSettings = client
        .put(format!("{base}/v1/settings"))
        .json(&json!({ "second_look_enabled": false }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(!off.second_look_enabled);
    assert!(off.second_look_key_configured, "the key is kept for the next time it is switched on");
    let run = post_run(&client, &base, &flagged_run("tracker-agent")).await;
    assert_eq!(run.report.status, VerdictStatus::SilentFailure);
    assert_eq!(asked.lock().unwrap().len(), 0);
}

/// A stand-in for a Slack webhook that counts what it is sent.
async fn spawn_alert_receiver() -> (String, Arc<Mutex<Vec<String>>>) {
    let got = Arc::new(Mutex::new(Vec::new()));
    let seen = got.clone();
    let app = axum::Router::new().route(
        "/hook",
        axum::routing::post(move |body: String| {
            let seen = seen.clone();
            async move {
                seen.lock().unwrap().push(body);
                "ok"
            }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}/hook"), got)
}

/// A run that goes to Needs review: a tool timed out and the closing message is not in
/// English, so the rules cannot tell whether the agent said so.
fn review_run(agent: &str, host: &str) -> UnredactedRun {
    let mut run = flagged_run(agent);
    run.id = uuid::Uuid::new_v4();
    run.identity.host_id = host.to_string();
    run.spans[0].input = Some(json!({ "month": "2026-12" }));
    run.spans[0].output = Some(json!({ "status": 504, "message": "Gateway Timeout" }));
    run.final_output = json!("Die offenen Rechnungen für Dezember sind überschaubar: insgesamt 14 Rechnungen, davon sind drei überfällig.");
    run
}

async fn alerts_after(got: &Arc<Mutex<Vec<String>>>) -> usize {
    tokio::time::sleep(std::time::Duration::from_millis(400)).await;
    got.lock().unwrap().len()
}

#[tokio::test]
async fn a_needs_review_run_alerts_only_on_a_hub_when_it_reaches_a_second_machine() {
    let client = Client::new();

    // On one person's computer it is kept in the list and nothing is sent.
    let (hook, got) = spawn_alert_receiver().await;
    let mut state = AppState::local(Arc::new(SqliteStore::in_memory().await.expect("sqlite")));
    state.webhook_config.slack_webhook_url = Some(hook);
    let base = spawn_server(state).await;
    let run = post_run(&client, &base, &review_run("billing-agent", "laptop-a")).await;
    assert_eq!(run.report.status, VerdictStatus::Caveat);
    assert_eq!(alerts_after(&got).await, 0);
    // A Silent failure still alerts there.
    post_run(&client, &base, &flagged_run("tracker-agent")).await;
    assert_eq!(alerts_after(&got).await, 1);

    // On a hub: nothing for the first machine, one alert when a second machine has it, and
    // nothing more after that.
    let (hook, got) = spawn_alert_receiver().await;
    let mut state = AppState::local(Arc::new(SqliteStore::in_memory().await.expect("sqlite")));
    state.mode = fm_server::ServerMode::Server;
    state.webhook_config.slack_webhook_url = Some(hook);
    let base = spawn_server(state).await;
    post_run(&client, &base, &review_run("billing-agent", "laptop-a")).await;
    post_run(&client, &base, &review_run("billing-agent", "laptop-a")).await;
    assert_eq!(alerts_after(&got).await, 0);
    post_run(&client, &base, &review_run("billing-agent", "laptop-b")).await;
    assert_eq!(alerts_after(&got).await, 1);
    post_run(&client, &base, &review_run("billing-agent", "laptop-c")).await;
    assert_eq!(alerts_after(&got).await, 1);
}
