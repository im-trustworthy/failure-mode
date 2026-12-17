//! What the companion says it checked, read back from the API the dashboard uses.
//!
//! The companion runs inside the test on a free local port with an in-memory database.

use std::sync::Arc;

use chrono::{Duration, Utc};
use fm_server::{build_router, AppState};
use fm_store::SqliteStore;
use reqwest::Client;
use serde_json::{json, Value};
use tokio::net::TcpListener;
use uuid::Uuid;

async fn start_companion() -> String {
    let store = Arc::new(SqliteStore::in_memory().await.expect("in-memory sqlite"));
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("a free local port");
    let base = format!("http://{}", listener.local_addr().expect("local address"));
    let router = build_router(AppState::local(store));
    tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            router.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await;
    });
    base
}

fn tool_span(id: &str, name: &str, at_ms: i64, output: Value) -> Value {
    let start = Utc::now() - Duration::seconds(60) + Duration::milliseconds(at_ms);
    json!({
        "id": id,
        "parent_id": null,
        "name": name,
        "kind": "tool",
        "started_at": start,
        "ended_at": start + Duration::milliseconds(300),
        "status": "ok",
        "input": {"query": "open orders"},
        "output": output,
        "attributes": {},
        "error": null,
    })
}

fn run(agent_id: &str, adapter: Option<&str>, spans: Vec<Value>, final_output: Value, count: Option<u64>) -> Value {
    let start = Utc::now() - Duration::seconds(60);
    let mut attributes = json!({});
    if let Some(adapter) = adapter {
        attributes["capture.adapter"] = json!(adapter);
        attributes["failuremode.closing_message"] = json!("captured");
    }
    json!({
        "id": Uuid::new_v4(),
        "identity": {
            "department_id": "local",
            "user_id": "tester",
            "host_id": "test-host",
            "agent_id": agent_id,
            "deployment_mode": "local",
            "agent_version": null,
            "model": null,
        },
        "started_at": start,
        "ended_at": start + Duration::seconds(20),
        "status": "ok",
        "spans": spans,
        "final_output": final_output,
        "output_item_count": count,
        "token_count": null,
        "mission_override": null,
        "attributes": attributes,
    })
}

async fn ingest(base: &str, run: &Value) -> Value {
    let response = Client::new()
        .post(format!("{base}/v1/runs"))
        .json(run)
        .send()
        .await
        .expect("post run");
    assert!(response.status().is_success(), "ingest returned {}", response.status());
    response.json().await.expect("the analyzed run is JSON")
}

fn orders(count: usize) -> Value {
    json!({"orders": (0..count).map(|i| json!({"id": i, "state": "open"})).collect::<Vec<_>>()})
}

async fn a_steady_job_then_a_small_one(base: &str, agent_id: &str) -> Value {
    for sizes in [100u64, 104, 98, 101, 99, 103, 100] {
        let earlier = run(
            agent_id,
            Some("claude_hook"),
            vec![tool_span("s1", "mcp__orders__list_orders", 100, orders(sizes as usize))],
            json!(format!("Exported {sizes} open orders.")),
            Some(sizes),
        );
        let analyzed = ingest(base, &earlier).await;
        assert_eq!(analyzed["report"]["status"], json!("healthy"), "{}", analyzed["report"]);
    }
    let small = run(
        agent_id,
        Some("claude_hook"),
        vec![tool_span("s1", "mcp__orders__list_orders", 100, orders(4))],
        json!("Exported 4 open orders."),
        Some(4),
    );
    ingest(base, &small).await
}

#[tokio::test]
async fn sessions_under_the_shared_default_agent_are_not_compared_with_each_other() {
    let base = start_companion().await;
    let analyzed = a_steady_job_then_a_small_one(&base, "claude-code").await;

    // Unrelated sessions share this agent id, so their sizes are not a baseline.
    assert_eq!(analyzed["report"]["status"], json!("healthy"), "{}", analyzed["report"]);
    let coverage = &analyzed["tier1"]["coverage"];
    assert_eq!(coverage["volume_baseline_applied"], json!(false));
    let what = analyzed["report"]["operator"]["what_happened"].as_str().unwrap();
    assert!(!what.contains("earlier runs"), "{what}");
}

#[tokio::test]
async fn a_named_agent_is_compared_with_its_own_earlier_runs() {
    let base = start_companion().await;
    let analyzed = a_steady_job_then_a_small_one(&base, "orders-export").await;

    assert_ne!(analyzed["report"]["status"], json!("healthy"), "{}", analyzed["report"]);
    let codes = analyzed["report"]["engineering"]["failure_codes"].to_string();
    assert!(codes.contains("BASELINE_VOLUME_DROP"), "{codes}");
    assert_eq!(analyzed["tier1"]["coverage"]["volume_baseline_applied"], json!(true));
}

#[tokio::test]
async fn every_run_reports_what_was_and_was_not_inspected() {
    let base = start_companion().await;
    let mut workspace = tool_span("s2", "Bash", 500, json!({"stdout": "ok", "stderr": ""}));
    workspace["attributes"]["failuremode.local_workspace_tool"] = json!(true);
    let run = run(
        "claude-code",
        Some("claude_hook"),
        vec![
            tool_span("s1", "mcp__orders__list_orders", 100, orders(3)),
            workspace,
            tool_span("s3", "mcp__orders__get_order", 900, Value::Null),
        ],
        json!("Three orders are open."),
        None,
    );
    let analyzed = ingest(&base, &run).await;
    let coverage = &analyzed["tier1"]["coverage"];
    assert_eq!(coverage["tool_calls"], json!(3), "{coverage}");
    assert_eq!(coverage["inspected"], json!(1), "{coverage}");
    assert_eq!(coverage["skipped_workspace"], json!(1), "{coverage}");
    assert_eq!(coverage["without_result"], json!(1), "{coverage}");
    assert_eq!(coverage["closing_message_captured"], json!(true), "{coverage}");

    let summary = analyzed["report"]["engineering"]["evidence_summary"].as_str().unwrap();
    assert!(summary.contains("Coverage: tool_calls=3 inspected=1 skipped_workspace=1 without_result=1"), "{summary}");
    let what = analyzed["report"]["operator"]["what_happened"].as_str().unwrap();
    assert!(what.contains("checked 1 tool result"), "{what}");
}

#[tokio::test]
async fn a_run_with_no_results_and_no_closing_message_is_not_verified() {
    let base = start_companion().await;
    let mut run = run(
        "claude-code",
        Some("claude_hook"),
        vec![
            tool_span("s1", "mcp__orders__list_orders", 100, Value::Null),
            tool_span("s2", "mcp__orders__get_order", 500, Value::Null),
        ],
        Value::Null,
        None,
    );
    run["attributes"]["failuremode.closing_message"] = json!("tool_output_fallback");
    let analyzed = ingest(&base, &run).await;

    assert_eq!(analyzed["report"]["status"], json!("caveat"), "{}", analyzed["report"]);
    assert_ne!(analyzed["report"]["operator"]["badge"], json!("Verified"));
    let what = analyzed["report"]["operator"]["what_happened"].as_str().unwrap();
    assert_eq!(
        what,
        "FailureMode recorded 2 tool calls but none of their results, and no closing message, so it could not check this run."
    );
}

#[tokio::test]
async fn mission_rules_nothing_judged_are_listed_in_the_api_and_the_report() {
    let base = start_companion().await;
    let contract = json!({
        "agent_id": "deal-desk",
        "department": "local",
        "mission": "Return enterprise accounts only. Deals over $50,000. Tone must be professional.",
        "critic_policy": "always",
    });
    let saved = Client::new()
        .put(format!("{base}/v1/contracts/deal-desk"))
        .json(&contract)
        .send()
        .await
        .expect("save contract");
    assert!(saved.status().is_success(), "saving the contract returned {}", saved.status());

    let deals = json!({"deals": [
        {"id": "d-1", "segment": "enterprise", "amount": 82000},
        {"id": "d-2", "segment": "enterprise", "amount": 61000}
    ]});
    let run = run(
        "deal-desk",
        None,
        vec![tool_span("s1", "crm.search_deals", 100, deals.clone())],
        deals,
        Some(2),
    );
    let analyzed = ingest(&base, &run).await;

    assert_eq!(analyzed["report"]["status"], json!("healthy"), "{}", analyzed["report"]);
    assert_eq!(
        analyzed["tier1"]["coverage"]["mission_rules_not_checked"],
        json!(["Deals over $50,000", "Tone must be professional"])
    );
    let report = analyzed["report"].to_string().to_ascii_lowercase();
    assert!(!report.contains("all mission requirements passed"), "{report}");
    let impact = analyzed["report"]["operator"]["impact"].as_str().unwrap();
    assert!(impact.contains("These mission rules were not checked"), "{impact}");
    let summary = analyzed["report"]["engineering"]["evidence_summary"].as_str().unwrap();
    assert!(summary.contains("Mission rules NOT CHECKED"), "{summary}");
}

#[tokio::test]
async fn the_run_list_and_the_counts_say_how_much_was_checked() {
    let base = start_companion().await;
    let client = Client::new();

    // One run with an outside tool result that was checked.
    let checked = run(
        "orders-agent",
        Some("claude_hook"),
        vec![tool_span("s1", "mcp__orders__list_orders", 100, orders(3))],
        json!("Three orders are open."),
        None,
    );
    // One run of the agent's own workspace tools only: nothing outside to check.
    let mut shell = tool_span("s1", "Bash", 100, json!({"stdout": "ok", "stderr": ""}));
    shell["attributes"]["failuremode.local_workspace_tool"] = json!(true);
    let workspace_only = run(
        "orders-agent",
        Some("claude_hook"),
        vec![shell],
        json!("Ran the tests. They pass."),
        None,
    );
    let checked_run = ingest(&base, &checked).await;
    let workspace_run = ingest(&base, &workspace_only).await;
    assert_eq!(checked_run["report"]["status"], json!("healthy"), "{}", checked_run["report"]);
    assert_eq!(workspace_run["report"]["status"], json!("healthy"), "{}", workspace_run["report"]);

    // The run list carries the same figures as each run's detail, so nothing has to be
    // read back out of a sentence.
    let list: Value = client
        .get(format!("{base}/v1/runs"))
        .send()
        .await
        .expect("list runs")
        .json()
        .await
        .expect("run list is JSON");
    let listed = |analyzed: &Value| {
        list["runs"]
            .as_array()
            .expect("runs")
            .iter()
            .find(|row| row["run_id"] == analyzed["run"]["id"])
            .cloned()
            .expect("the run is listed")
    };
    assert_eq!(listed(&checked_run)["coverage"], checked_run["tier1"]["coverage"]);
    assert_eq!(listed(&checked_run)["coverage"]["inspected"], json!(1));
    assert_eq!(listed(&workspace_run)["coverage"], workspace_run["tier1"]["coverage"]);
    assert_eq!(listed(&workspace_run)["coverage"]["inspected"], json!(0));
    assert_eq!(listed(&workspace_run)["coverage"]["skipped_workspace"], json!(1));

    // The fleet summary keeps the one clean count and adds the split.
    let fleet: Value = client
        .get(format!("{base}/v1/fleet/summary"))
        .send()
        .await
        .expect("fleet summary")
        .json()
        .await
        .expect("fleet summary is JSON");
    assert_eq!(fleet["healthy_runs"], json!(2), "{fleet}");
    assert_eq!(fleet["verified_runs"], json!(1), "{fleet}");
    assert_eq!(fleet["nothing_to_check_runs"], json!(1), "{fleet}");
    assert_eq!(fleet["agents"][0]["verified_runs"], json!(1), "{fleet}");
    assert_eq!(fleet["agents"][0]["nothing_to_check_runs"], json!(1), "{fleet}");

    // So do the daily counts: every day's runs are flagged + verified + nothing to check.
    let daily: Value = client
        .get(format!("{base}/v1/stats/daily?days=2"))
        .send()
        .await
        .expect("daily stats")
        .json()
        .await
        .expect("daily stats are JSON");
    assert_eq!(daily["totals"]["runs"], json!([0, 2]), "{daily}");
    assert_eq!(daily["totals"]["flagged"], json!([0, 0]), "{daily}");
    assert_eq!(daily["totals"]["verified"], json!([0, 1]), "{daily}");
    assert_eq!(daily["totals"]["nothing_to_check"], json!([0, 1]), "{daily}");
    assert_eq!(daily["agents"][0]["verified"], json!([0, 1]), "{daily}");
    assert_eq!(daily["agents"][0]["nothing_to_check"], json!([0, 1]), "{daily}");
}
