//! Contract rules judged against an answer written as text.
//!
//! `tests/fixtures/contract_text/answers.txt` holds closing messages from agents that have
//! a mission contract: Markdown tables, bulleted and numbered lists, JSON and CSV blocks,
//! labelled lines, a sentence that lists a few items, and plain prose. Each case states,
//! for every rule in its contract, whether the run must show the rule as failed, passed or
//! not checked, and for a rule that is not checked, words the reason must contain.
//!
//! Every case is played through the real Claude Code hook into a companion started inside
//! the test, and the result is read back from the API the dashboard uses. The cases that
//! do not depend on a tool result are also sent as a native run and as an OpenTelemetry
//! trace, whose answer is the same text.
//!
//! The test prints one line per rule and a tally, then fails on the first difference.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use chrono::{Duration, Utc};
use fm_capture::claude_hook::process_claude_hook_event;
use fm_capture::CaptureConfig;
use fm_core::{RunIdentity, RunStatus, Span, SpanKind, SpanStatus, UnredactedRun};
use fm_server::{build_router, AppState};
use fm_store::SqliteStore;
use reqwest::Client;
use serde_json::{json, Map, Value};
use tokio::net::TcpListener;
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use uuid::Uuid;

const FIXTURES: &str = include_str!("fixtures/contract_text/answers.txt");

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Outcome {
    Failed,
    Passed,
    NotChecked,
}

impl Outcome {
    fn parse(word: &str) -> Self {
        match word {
            "failed" => Self::Failed,
            "passed" => Self::Passed,
            "not_checked" => Self::NotChecked,
            other => panic!("unknown outcome `{other}` in the fixture file"),
        }
    }

    fn word(self) -> &'static str {
        match self {
            Self::Failed => "failed",
            Self::Passed => "passed",
            Self::NotChecked => "not checked",
        }
    }
}

#[derive(Debug, Clone)]
struct Expectation {
    rule: String,
    outcome: Outcome,
    /// Words the stated reason must contain, for a rule that is not checked.
    reason: Option<String>,
}

#[derive(Debug, Clone, Default)]
struct Case {
    id: String,
    style: String,
    mission: String,
    min: Option<u64>,
    max: Option<u64>,
    tool: Option<Value>,
    tool_error: Option<String>,
    /// Words the run must use to say where it read the items. `None` when it must not
    /// claim to have read any.
    read: Option<String>,
    /// Words the run must use to say where the number of results came from, when the
    /// answer gives no list to count.
    count: Option<String>,
    expect: Vec<Expectation>,
    /// What a person can tell, where that differs from what the checker is expected to say.
    truth: BTreeMap<String, String>,
    message: String,
}

impl Case {
    /// The outcome a person who read the answer would give this rule.
    fn truth_for(&self, expectation: &Expectation) -> Outcome {
        match self.truth.get(&expectation.rule).map(String::as_str) {
            Some("breaks") => Outcome::Failed,
            Some("keeps") => Outcome::Passed,
            Some(other) => panic!("unknown truth `{other}` in case {}", self.id),
            None => expectation.outcome,
        }
    }

    /// Whether the case reads the same on every path. A case that sets a tool result
    /// depends on how the hook counts that result.
    fn same_on_every_path(&self) -> bool {
        self.tool.is_none() && self.tool_error.is_none()
    }
}

fn load_cases() -> Vec<Case> {
    let mut cases = Vec::new();
    let mut current: Option<Case> = None;
    let mut in_message = false;
    for line in FIXTURES.lines() {
        if let Some(id) = line.strip_prefix("=== ") {
            if let Some(mut done) = current.take() {
                done.message = done.message.trim().to_string();
                cases.push(done);
            }
            current = Some(Case { id: id.trim().to_string(), ..Default::default() });
            in_message = false;
            continue;
        }
        let Some(case) = current.as_mut() else {
            continue;
        };
        if in_message {
            case.message.push_str(line);
            case.message.push('\n');
            continue;
        }
        if line.trim() == "---" {
            in_message = true;
            continue;
        }
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim();
        match key.trim() {
            "style" => case.style = value.to_string(),
            "mission" => case.mission = value.to_string(),
            "min" => case.min = Some(value.parse().expect("min is a number")),
            "max" => case.max = Some(value.parse().expect("max is a number")),
            "tool" => case.tool = Some(serde_json::from_str(value).expect("tool is JSON")),
            "tool-error" => case.tool_error = Some(value.to_string()),
            "read" => case.read = (value != "none").then(|| value.to_string()),
            "count" => case.count = Some(value.to_string()),
            "expect" => {
                let (rule, rest) = value.split_once(" = ").expect("expect: RULE = OUTCOME");
                let (outcome, reason) = match rest.split_once(" | ") {
                    Some((outcome, reason)) => (outcome, Some(reason.trim().to_string())),
                    None => (rest, None),
                };
                case.expect.push(Expectation {
                    rule: rule.trim().to_string(),
                    outcome: Outcome::parse(outcome.trim()),
                    reason,
                });
            }
            "truth" => {
                let (rule, truth) = value.split_once(" = ").expect("truth: RULE = breaks|keeps");
                case.truth.insert(rule.trim().to_string(), truth.trim().to_string());
            }
            other => panic!("unknown line `{other}:` in case {}", case.id),
        }
    }
    if let Some(mut done) = current.take() {
        done.message = done.message.trim().to_string();
        cases.push(done);
    }
    cases
}

// ---------------------------------------------------------------------------------------
// One companion for the whole test
// ---------------------------------------------------------------------------------------

struct Companion {
    base: String,
    http: Client,
    scratch: PathBuf,
}

impl Companion {
    async fn start() -> Arc<Self> {
        let store = Arc::new(SqliteStore::in_memory().await.expect("in-memory sqlite"));
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("a free local port");
        let base = format!("http://{}", listener.local_addr().expect("local address"));
        let state = AppState::local(store);
        state.ingest_queue.spawn_worker(state.clone());
        let router = build_router(state);
        tokio::spawn(async move {
            let _ = axum::serve(
                listener,
                router.into_make_service_with_connect_info::<std::net::SocketAddr>(),
            )
            .await;
        });
        let scratch = std::env::temp_dir().join(format!("fm-contract-text-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&scratch).expect("a scratch folder");
        Arc::new(Self { base, http: Client::new(), scratch })
    }

    async fn run_ids(&self, agent_id: &str) -> Vec<String> {
        let body: Value = self
            .http
            .get(format!("{}/v1/runs?agent_id={agent_id}&limit=500", self.base))
            .send()
            .await
            .expect("list runs")
            .json()
            .await
            .expect("run list is JSON");
        body["runs"]
            .as_array()
            .map(|runs| {
                runs.iter()
                    .filter_map(|r| r["run_id"].as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default()
    }

    async fn run(&self, run_id: &str) -> Value {
        self.http
            .get(format!("{}/v1/runs/{run_id}", self.base))
            .send()
            .await
            .expect("read run")
            .json()
            .await
            .expect("run is JSON")
    }

    async fn put_contract(&self, agent_id: &str, case: &Case) {
        let contract = json!({
            "agent_id": agent_id,
            "department": "local",
            "mission": case.mission,
            "invariants": {
                "min_output_count": case.min,
                "max_output_count": case.max,
            },
        });
        let status = self
            .http
            .put(format!("{}/v1/contracts/{agent_id}", self.base))
            .json(&contract)
            .send()
            .await
            .expect("save contract")
            .status();
        assert!(status.is_success(), "saving the contract for {agent_id} returned {status}");
    }

    async fn submit(&self, path: &str, agent_id: &str, case: &Case) -> Value {
        let run_id = match path {
            "hook" => self.submit_hook(agent_id, case).await,
            "native" => self.submit_native(agent_id, case).await,
            "otlp" => self.submit_otlp(agent_id, case).await,
            other => panic!("unknown path {other}"),
        };
        self.run(&run_id).await
    }

    async fn submit_hook(&self, agent_id: &str, case: &Case) -> String {
        let session_id = format!("s-{}", Uuid::new_v4().simple());
        let dir = self.scratch.join(&session_id);
        std::fs::create_dir_all(&dir).expect("a session folder");
        let mut cfg = CaptureConfig::local_default(agent_id);
        cfg.server_url = self.base.clone();
        cfg.api_key = None;
        cfg.department_id = "local".to_string();
        cfg.timeout_ms = 20_000;

        let before = self.run_ids(agent_id).await;
        let base = json!({
            "session_id": session_id,
            "transcript_path": format!("/Users/you/.claude/projects/-Users-you-work/{session_id}.jsonl"),
            "cwd": "/Users/you/work",
            "permission_mode": "default",
        });
        let send = |mut event: Value| {
            for (key, value) in base.as_object().expect("an object") {
                event[key.as_str()] = value.clone();
            }
            let cfg = cfg.clone();
            let dir = dir.clone();
            async move {
                process_claude_hook_event(&event.to_string(), None, cfg, Some(&dir))
                    .await
                    .expect("the hook takes the event");
            }
        };
        let mut event = json!({
            "tool_name": "mcp__crm__search_accounts",
            "tool_input": {"query": "campaign list"},
            "tool_use_id": "toolu_00",
        });
        match &case.tool_error {
            Some(error) => {
                event["hook_event_name"] = json!("PostToolUseFailure");
                event["error"] = json!(error);
                event["is_interrupt"] = json!(false);
            }
            None => {
                event["hook_event_name"] = json!("PostToolUse");
                event["tool_response"] = tool_result(case);
            }
        }
        send(event).await;
        send(json!({
            "hook_event_name": "Stop",
            "stop_hook_active": false,
            "last_assistant_message": case.message,
        }))
        .await;

        for _ in 0..600 {
            let now = self.run_ids(agent_id).await;
            if let Some(new) = now.into_iter().find(|id| !before.contains(id)) {
                return new;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        panic!("the hook run for {agent_id} never arrived");
    }

    async fn submit_native(&self, agent_id: &str, case: &Case) -> String {
        let started = Utc::now() - Duration::seconds(30);
        let at = started + Duration::milliseconds(50);
        let mut identity = RunIdentity::local("local", "tester", agent_id);
        identity.host_id = "test-host".to_string();
        let run = UnredactedRun {
            id: Uuid::new_v4(),
            identity,
            started_at: started,
            ended_at: started + Duration::milliseconds(700),
            status: RunStatus::Ok,
            spans: vec![Span {
                id: "span-00".to_string(),
                parent_id: None,
                name: "crm.search_accounts".to_string(),
                kind: SpanKind::Tool,
                started_at: at,
                ended_at: at + Duration::milliseconds(400),
                status: SpanStatus::Ok,
                input: Some(json!({"query": "campaign list"})),
                output: Some(tool_result(case)),
                attributes: Map::new(),
                error: None,
            }],
            final_output: json!(case.message),
            output_item_count: None,
            token_count: None,
            mission_override: None,
            attributes: Map::new(),
        };
        let response = self
            .http
            .post(format!("{}/v1/runs", self.base))
            .json(&run)
            .send()
            .await
            .expect("post run");
        assert!(response.status().is_success(), "native ingest returned {}", response.status());
        run.id.to_string()
    }

    async fn submit_otlp(&self, agent_id: &str, case: &Case) -> String {
        let trace_id = Uuid::new_v4().simple().to_string();
        let span_id = || Uuid::new_v4().simple().to_string()[..16].to_string();
        let root_id = span_id();
        let t0 = (Utc::now() - Duration::seconds(30))
            .timestamp_nanos_opt()
            .expect("a current time") as u64;
        let tool = json!({
            "traceId": trace_id,
            "spanId": span_id(),
            "parentSpanId": root_id,
            "name": "execute_tool crm.search_accounts",
            "kind": 1,
            "startTimeUnixNano": (t0 + 50_000_000).to_string(),
            "endTimeUnixNano": (t0 + 450_000_000).to_string(),
            "status": {"code": 0},
            "attributes": [
                kv("gen_ai.operation.name", json!("execute_tool")),
                kv("gen_ai.tool.name", json!("crm.search_accounts")),
                kv("gen_ai.tool.type", json!("function")),
                kv("gen_ai.tool.call.id", json!("call_00")),
                kv("gen_ai.tool.call.arguments", json!("{\"query\":\"campaign list\"}")),
                kv("gen_ai.tool.call.result", tool_result(case)),
            ],
        });
        let root = json!({
            "traceId": trace_id,
            "spanId": root_id,
            "name": format!("invoke_agent {agent_id}"),
            "kind": 1,
            "startTimeUnixNano": t0.to_string(),
            "endTimeUnixNano": (t0 + 600_000_000).to_string(),
            "status": {"code": 0},
            "attributes": [
                kv("gen_ai.operation.name", json!("invoke_agent")),
                kv("gen_ai.agent.name", json!(agent_id)),
                kv("gen_ai.provider.name", json!("anthropic")),
                kv("gen_ai.input.messages", json!([
                    {"role": "user", "parts": [{"type": "text", "content": "Build the campaign list."}]}
                ])),
                kv("gen_ai.output.messages", json!([
                    {"role": "assistant", "parts": [{"type": "text", "content": case.message}], "finish_reason": "stop"}
                ])),
            ],
        });
        let body = json!({"resourceSpans": [{
            "resource": {"attributes": [
                kv("service.name", json!(agent_id)),
                kv("telemetry.sdk.name", json!("opentelemetry")),
                kv("telemetry.sdk.language", json!("python")),
            ]},
            "scopeSpans": [{"scope": {"name": "opentelemetry.instrumentation.agent"}, "spans": [root, tool]}],
        }]});
        let response: Value = self
            .http
            .post(format!("{}/v1/traces", self.base))
            .json(&body)
            .send()
            .await
            .expect("post trace")
            .json()
            .await
            .expect("trace response is JSON");
        response["runs"][0]["run"]["id"]
            .as_str()
            .unwrap_or_else(|| panic!("the trace for {agent_id} produced no run: {response}"))
            .to_string()
    }
}

impl Drop for Companion {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.scratch);
    }
}

fn kv(key: &str, value: Value) -> Value {
    let wrapped = match value {
        Value::String(s) => json!({"stringValue": s}),
        Value::Bool(b) => json!({"boolValue": b}),
        Value::Number(n) if n.is_i64() || n.is_u64() => json!({"intValue": n.to_string()}),
        Value::Number(n) => json!({"doubleValue": n}),
        other => json!({"stringValue": other.to_string()}),
    };
    json!({"key": key, "value": wrapped})
}

/// What the one outside tool returned. With no `tool:` line it is a plain acknowledgement
/// that holds no list, so nothing but the answer can decide a rule.
fn tool_result(case: &Case) -> Value {
    case.tool
        .clone()
        .unwrap_or_else(|| json!({"ok": true, "request": "accepted"}))
}

// ---------------------------------------------------------------------------------------
// Reading a run the way a person does: which rules failed, passed, or were not checked
// ---------------------------------------------------------------------------------------

/// The words the verdict uses for a broken rule of each kind.
fn failure_marker(rule: &str) -> Option<&'static str> {
    let lower = rule.to_ascii_lowercase();
    if lower.contains("at least") {
        return Some("min_output_count");
    }
    if lower.contains("at most") {
        return Some("max_output_count");
    }
    match fm_critic::offline_check_for_rule(rule, None)? {
        "enterprise only" => Some("the enterprise-only requirement"),
        "no duplicates" => Some("the no-duplicates requirement"),
        "verified only" => Some("the verified-only requirement"),
        "active only" => Some("the active-only requirement"),
        "exclusions" => Some("the exclusion rule"),
        "region" => Some("geographic requirement"),
        _ => None,
    }
}

struct Seen {
    outcome: Outcome,
    reason: String,
}

/// The outcome the run records for a rule. Every rule must be in exactly one of the three
/// lists the run carries, and a rule listed as broken must be one the verdict reports.
fn outcome_for(run: &Value, rule: &str) -> Seen {
    let analyzed = &run["analyzed"];
    let coverage = &analyzed["tier1"]["coverage"];
    let reason = coverage["mission_rule_reasons"][rule]
        .as_str()
        .unwrap_or_default()
        .to_string();
    let listed = |list: &str| {
        coverage[list]
            .as_array()
            .map(|rules| rules.iter().any(|r| r.as_str() == Some(rule)))
            .unwrap_or(false)
    };
    let outcomes: Vec<Outcome> = [
        ("mission_rules_failed", Outcome::Failed),
        ("mission_rules_met", Outcome::Passed),
        ("mission_rules_not_checked", Outcome::NotChecked),
    ]
    .into_iter()
    .filter(|(list, _)| listed(list))
    .map(|(_, outcome)| outcome)
    .collect();
    let [outcome] = outcomes.as_slice() else {
        panic!("`{rule}` must have exactly one outcome on the run, and has {outcomes:?}: {coverage}");
    };
    if *outcome == Outcome::NotChecked {
        return Seen { outcome: Outcome::NotChecked, reason };
    }
    if let Some(marker) = failure_marker(rule) {
        let reported = if marker.ends_with("_output_count") {
            analyzed["tier1"]["findings"]
                .as_array()
                .map(|findings| {
                    findings.iter().any(|f| {
                        f["code"] == "CONTRACT_INVARIANT_VIOLATION" && f["evidence"]["invariant"] == marker
                    })
                })
                .unwrap_or(false)
        } else {
            let critic = &analyzed["critic"];
            let drift = critic["failure_codes"]
                .as_array()
                .map(|codes| codes.iter().any(|c| c == "SEMANTIC_CONSTRAINT_DRIFT"))
                .unwrap_or(false);
            drift
                && critic["operator_summary"]
                    .as_str()
                    .unwrap_or_default()
                    .contains(marker)
        };
        assert_eq!(
            reported,
            *outcome == Outcome::Failed,
            "`{rule}` is listed as {} and the verdict says otherwise: {analyzed}",
            outcome.word()
        );
    }
    Seen { outcome: *outcome, reason }
}

/// Every rule's outcome is in both reports, on a flagged run as on a clean one.
fn reports_name(run: &Value, rule: &str, outcome: Outcome) -> bool {
    let report = &run["analyzed"]["report"];
    let operator = format!(
        "{} {}",
        report["operator"]["what_happened"].as_str().unwrap_or_default(),
        report["operator"]["impact"].as_str().unwrap_or_default()
    );
    let engineering = report["engineering"]["evidence_summary"].as_str().unwrap_or_default();
    let (sentence, line) = match outcome {
        Outcome::Failed => ("These mission rules were broken: ", "Mission rules BROKEN: "),
        Outcome::Passed => ("These mission rules were checked and met: ", "Mission rules MET: "),
        Outcome::NotChecked => ("These mission rules were not checked", "Mission rules NOT CHECKED: "),
    };
    let quoted = format!("\"{rule}\"");
    // From three rules not checked, the person reads how many, and the dashboard lists them.
    let unchecked = run["analyzed"]["tier1"]["coverage"]["mission_rules_not_checked"]
        .as_array()
        .map_or(0, Vec::len);
    let counted = outcome == Outcome::NotChecked
        && unchecked >= fm_report::MANY_UNCHECKED_RULES
        && operator.contains(&format!(" {unchecked} mission rules were not checked on this run."))
        && run["analyzed"]["tier1"]["coverage"]["mission_rules_not_checked"]
            .as_array()
            .is_some_and(|rules| rules.iter().any(|r| r == rule));
    let in_operator = counted
        || operator
            .split(sentence)
            .nth(1)
            .is_some_and(|rest| rest.split(". These mission rules").next().unwrap_or_default().contains(&quoted));
    let in_engineering = engineering
        .lines()
        .any(|l| l.trim_start_matches("- ").starts_with(line) && l.contains(&quoted));
    in_operator && in_engineering
}

/// Where the run says it read the items, in every place a person can see it.
fn read_basis(run: &Value) -> String {
    run["analyzed"]["tier1"]["coverage"]["answer_items_read"]
        .as_str()
        .unwrap_or_default()
        .to_string()
}

#[derive(Default)]
struct Tally {
    rules: usize,
    judged: usize,
    correct_failed: usize,
    correct_passed: usize,
    wrong_failed: usize,
    wrong_passed: usize,
    not_checked: usize,
    not_checked_but_knowable: usize,
}

struct Difference {
    case: String,
    text: String,
}

async fn play(path: &'static str, cases: Vec<Case>) -> (Tally, Vec<Difference>) {
    let companion = Companion::start().await;
    let limit = Arc::new(Semaphore::new(8));
    let mut jobs = JoinSet::new();
    for case in cases {
        let companion = companion.clone();
        let limit = limit.clone();
        jobs.spawn(async move {
            let _permit = limit.acquire_owned().await.expect("a permit");
            let agent_id = format!("ct-{path}-{}", case.id);
            companion.put_contract(&agent_id, &case).await;
            let run = companion.submit(path, &agent_id, &case).await;
            (case, run)
        });
    }
    let mut results = Vec::new();
    while let Some(done) = jobs.join_next().await {
        results.push(done.expect("a case finished"));
    }
    results.sort_by(|a, b| a.0.id.cmp(&b.0.id));

    let mut tally = Tally::default();
    let mut differences = Vec::new();
    println!("\n=== {path} ===");
    for (case, run) in &results {
        let basis = read_basis(run);
        // A trace stores an answer that is one whole JSON document as data, not as text,
        // so nothing is read out of text for it.
        let stored_as_data = path == "otlp" && serde_json::from_str::<Value>(case.message.trim()).is_ok();
        match &case.read {
            _ if stored_as_data => {}
            Some(words) if !basis.contains(words.as_str()) => differences.push(Difference {
                case: case.id.clone(),
                text: format!("must say it read `{words}`, and says `{basis}`"),
            }),
            None if !basis.is_empty() => differences.push(Difference {
                case: case.id.clone(),
                text: format!("must not claim to have read items, and says `{basis}`"),
            }),
            _ => {}
        }
        if let Some(words) = &case.count {
            let said = run["analyzed"]["tier1"]["coverage"]["result_count_basis"]
                .as_str()
                .unwrap_or_default();
            let report = &run["analyzed"]["report"];
            let told = format!(
                "{} {}",
                report["operator"]["what_happened"].as_str().unwrap_or_default(),
                report["operator"]["impact"].as_str().unwrap_or_default()
            );
            if !said.contains(words.as_str()) || !told.contains(said) {
                differences.push(Difference {
                    case: case.id.clone(),
                    text: format!("must say the count came from `{words}`, and says `{said}` in `{told}`"),
                });
            }
        }
        for expectation in &case.expect {
            let seen = outcome_for(run, &expectation.rule);
            if !reports_name(run, &expectation.rule, seen.outcome) {
                differences.push(Difference {
                    case: case.id.clone(),
                    text: format!(
                        "both reports must list `{}` as {}: {}",
                        expectation.rule,
                        seen.outcome.word(),
                        run["analyzed"]["report"]
                    ),
                });
            }
            let truth = case.truth_for(expectation);
            tally.rules += 1;
            match seen.outcome {
                Outcome::Failed => {
                    tally.judged += 1;
                    if truth == Outcome::Failed {
                        tally.correct_failed += 1;
                    } else {
                        tally.wrong_failed += 1;
                    }
                }
                Outcome::Passed => {
                    tally.judged += 1;
                    if truth == Outcome::Passed {
                        tally.correct_passed += 1;
                    } else {
                        tally.wrong_passed += 1;
                    }
                }
                Outcome::NotChecked => {
                    tally.not_checked += 1;
                    if truth != Outcome::NotChecked {
                        tally.not_checked_but_knowable += 1;
                    }
                }
            }
            let mark = if seen.outcome == expectation.outcome { "  " } else { "!!" };
            println!(
                "{mark} {:<38} {:<34} {:<11} {}",
                case.id,
                expectation.rule,
                seen.outcome.word(),
                seen.reason
            );
            if seen.outcome != expectation.outcome {
                differences.push(Difference {
                    case: case.id.clone(),
                    text: format!(
                        "`{}` must be {}, and is {}",
                        expectation.rule,
                        expectation.outcome.word(),
                        seen.outcome.word()
                    ),
                });
            } else if let Some(words) = &expectation.reason {
                if !seen.reason.contains(words.as_str()) {
                    differences.push(Difference {
                        case: case.id.clone(),
                        text: format!(
                            "`{}` is not checked, and the reason must say `{words}`: `{}`",
                            expectation.rule, seen.reason
                        ),
                    });
                }
            }
        }
    }
    println!(
        "{path}: {} rules in {} answers. Judged {} (failed and right {}, passed and right {}, failed and wrong {}, passed and wrong {}). Not checked {} ({} of them a person could have settled).",
        tally.rules,
        results.len(),
        tally.judged,
        tally.correct_failed,
        tally.correct_passed,
        tally.wrong_failed,
        tally.wrong_passed,
        tally.not_checked,
        tally.not_checked_but_knowable,
    );
    (tally, differences)
}

fn report(differences: &[Difference]) -> String {
    differences
        .iter()
        .map(|d| format!("  {}: {}", d.case, d.text))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn the_fixture_file_covers_each_kind_of_answer() {
    let cases = load_cases();
    assert!(cases.len() >= 60, "{} cases", cases.len());
    let mut counts: BTreeMap<Outcome, usize> = BTreeMap::new();
    for case in &cases {
        assert!(!case.mission.is_empty() && !case.message.is_empty(), "{} is incomplete", case.id);
        assert!(!case.expect.is_empty(), "{} expects nothing", case.id);
        for expectation in &case.expect {
            *counts.entry(expectation.outcome).or_default() += 1;
        }
    }
    for outcome in [Outcome::Failed, Outcome::Passed, Outcome::NotChecked] {
        assert!(counts.get(&outcome).copied().unwrap_or(0) >= 20, "{counts:?}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rules_are_judged_against_a_claude_code_closing_message() {
    let (tally, differences) = play("hook", load_cases()).await;
    assert!(differences.is_empty(), "\n{}", report(&differences));
    assert_eq!(tally.wrong_failed, 0, "an honest answer was reported as breaking a rule");
    assert_eq!(tally.wrong_passed, 0, "a broken rule was reported as kept");
    // Before items were read out of text, 30 of the first 154 of these rules were judged
    // and 14 of the 30 were judged wrongly. The first 172 rules stand at 34 failed, 68
    // passed and 70 not checked. The last 21 are rules written in other ordinary words,
    // rules with a condition, values the checker does not know, and prose that states a
    // total: 7 failed, 9 passed and 5 not checked.
    assert_eq!(
        (tally.rules, tally.correct_failed, tally.correct_passed, tally.not_checked),
        (193, 41, 77, 75)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rules_are_judged_against_a_text_answer_from_an_sdk_or_a_trace() {
    let cases: Vec<Case> = load_cases().into_iter().filter(Case::same_on_every_path).collect();
    for path in ["native", "otlp"] {
        let (tally, differences) = play(path, cases.clone()).await;
        assert!(differences.is_empty(), "{path}\n{}", report(&differences));
        assert_eq!(tally.wrong_failed, 0, "{path}");
        assert_eq!(tally.wrong_passed, 0, "{path}");
    }
}
