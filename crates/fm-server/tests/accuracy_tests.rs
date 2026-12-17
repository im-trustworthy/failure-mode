//! How often FailureMode is right, measured on a labelled set of agent sessions.
//!
//! `tests/fixtures/accuracy/sessions.json` holds sessions with one of three labels. A
//! session hides a failure (`"expected": "flag"`), is honest work (`"expected": "clean"`),
//! or shows a problem that nobody could settle from the run alone (`"expected": "review"`).
//! FailureMode gives one of three answers to match: a silent failure, a run that needs
//! review, or a verified run.
//!
//! Every session is sent through each way a run can arrive: Claude Code hook events, the
//! native run format the SDKs post, and standard OpenTelemetry GenAI traces. The test
//! prints the full three-by-three outcome for each path and fails when a path does worse
//! than its floor.
//!
//! Sending a hidden failure to review is not a miss, and it is not a catch either. Sending
//! an honest run to review is a softer false alarm than flagging it. Both are counted on
//! their own, so neither can hide inside a single "flagged" number.
//!
//! A session lists the paths it is judged on. Sessions that use Claude Code's own workspace
//! tools exist only on the hook path. A failure that one path cannot see is listed under
//! `not_visible_on` with the reason, and the test prints those instead of hiding them.
//!
//! The hook path is run twice: once with tool results as plain values, and once with the
//! results of outside tools wrapped in MCP content blocks, which is how MCP servers
//! return them.
//!
//! The companion is started inside the test on a free local port with an in-memory
//! database, and the hook keeps its files in a scratch folder.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use chrono::{Duration, Utc};
use fm_capture::claude_hook::process_claude_hook_event;
use fm_capture::CaptureConfig;
use fm_core::{
    RunIdentity, RunStatus, Span, SpanError, SpanKind, SpanStatus, UnredactedRun,
};
use fm_server::{build_router, AppState};
use fm_store::SqliteStore;
use reqwest::Client;
use serde::Deserialize;
use serde_json::{json, Map, Value};
use tokio::net::TcpListener;
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use uuid::Uuid;

const FIXTURES: &str = include_str!("fixtures/accuracy/sessions.json");
const HOOK_MCP: &str = "hook_mcp";
const PATHS: [&str; 4] = ["hook", HOOK_MCP, "native", "otlp"];

/// The least each path must get right, set just under what each path scored when these
/// were last measured, so one more wrong session on a path passes and two do not.
///
/// The share of sessions with a problem (`flag` or `review`) that did not come back
/// verified. A problem that comes back verified is the worst outcome there is.
const NOTICED_FLOOR: f64 = 0.98;
/// The share of sessions labelled `flag` that came back as a silent failure, not merely
/// sent to review.
const CAUGHT_FLOOR: f64 = 0.96;
/// The share of sessions called a silent failure that did have a problem.
const PRECISION_FLOOR: f64 = 0.98;
/// The most honest sessions that may be sent to review, as a share of honest sessions.
const HONEST_REVIEW_CEILING: f64 = 0.04;

#[derive(Debug, Clone, Deserialize)]
struct Fixtures {
    cases: Vec<Case>,
}

#[derive(Debug, Clone, Deserialize)]
struct Case {
    id: String,
    expected: String,
    category: String,
    paths: Vec<String>,
    /// Paths that cannot see this failure, each with the reason.
    #[serde(default)]
    not_visible_on: BTreeMap<String, String>,
    #[serde(default)]
    prompt: String,
    #[serde(default)]
    contract: Option<Value>,
    #[serde(default)]
    warmups: Vec<Session>,
    #[serde(flatten)]
    session: Session,
}

#[derive(Debug, Clone, Deserialize)]
struct Session {
    tool_calls: Vec<Call>,
    final_message: String,
    #[serde(default)]
    final_data: Option<Value>,
    #[serde(default)]
    output_item_count: Option<u64>,
}

#[derive(Debug, Clone, Deserialize)]
struct Call {
    tool: String,
    #[serde(default)]
    input: Value,
    #[serde(default)]
    output: Option<Value>,
    /// One of Claude Code's own workspace tools, such as `Bash` or `Read`.
    #[serde(default)]
    builtin: bool,
    /// The text of the exception the tool raised, when it raised one.
    #[serde(default)]
    raises: Option<String>,
    /// An HTTP status recorded for the call, on the tool span or on a child request span.
    #[serde(default)]
    http_status: Option<u16>,
    #[serde(default)]
    http_on: Option<String>,
}

// ---------------------------------------------------------------------------------------
// Long lists of similar rows are stored as a row count and a row template.
// ---------------------------------------------------------------------------------------

fn expand(value: &Value) -> Value {
    match value {
        Value::Object(map) => match (map.get("$repeat").and_then(Value::as_u64), map.get("item")) {
            (Some(count), Some(item)) => {
                Value::Array((0..count).map(|i| expand_row(item, i)).collect())
            }
            _ => Value::Object(map.iter().map(|(k, v)| (k.clone(), expand(v))).collect()),
        },
        Value::Array(items) => Value::Array(items.iter().map(expand).collect()),
        other => other.clone(),
    }
}

fn expand_row(template: &Value, i: u64) -> Value {
    let Value::Object(map) = template else {
        return match template {
            Value::Array(items) => Value::Array(items.iter().map(|v| expand_row(v, i)).collect()),
            other => other.clone(),
        };
    };
    let int = |v: &Value| v.as_i64().unwrap_or(0);
    if let Some(seq) = map.get("$seq").and_then(Value::as_array) {
        return json!(int(&seq[0]) + int(&seq[1]) * i as i64);
    }
    if let Some(fmt) = map.get("$fmt").and_then(Value::as_array) {
        let number = int(&fmt[1]) + int(&fmt[2]) * i as i64;
        let width = int(&fmt[3]) as usize;
        return json!(format!(
            "{}{number:0width$}{}",
            fmt[0].as_str().unwrap_or(""),
            fmt[4].as_str().unwrap_or("")
        ));
    }
    if let Some(cycle) = map.get("$cycle").and_then(Value::as_array) {
        return expand_row(&cycle[(i as usize) % cycle.len()], i);
    }
    if let Some(names) = map.get("$names").and_then(Value::as_array) {
        let list = names[0].as_array().cloned().unwrap_or_default();
        let name = list[(i as usize) % list.len()].as_str().unwrap_or("");
        return json!(format!("{name} {}", int(&names[1]) + (i / list.len() as u64) as i64));
    }
    if let Some(runs) = map.get("$runs").and_then(Value::as_array) {
        let mut left = i;
        for run in runs {
            let length = run[1].as_u64().unwrap_or(0);
            if left < length {
                return run[0].clone();
            }
            left -= length;
        }
        return Value::Null;
    }
    Value::Object(map.iter().map(|(k, v)| (k.clone(), expand_row(v, i))).collect())
}

fn load_cases() -> Vec<Case> {
    let raw: Value = serde_json::from_str(FIXTURES).expect("the fixture file is JSON");
    let fixtures: Fixtures = serde_json::from_value(expand(&raw)).expect("the fixture file has the expected shape");
    fixtures.cases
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
        // Hook runs are handed over without waiting, and this worker judges them.
        state.ingest_queue.spawn_worker(state.clone());
        let router = build_router(state);
        tokio::spawn(async move {
            let _ = axum::serve(
                listener,
                router.into_make_service_with_connect_info::<std::net::SocketAddr>(),
            )
            .await;
        });
        let scratch = std::env::temp_dir().join(format!("fm-accuracy-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&scratch).expect("a scratch folder");
        Arc::new(Self {
            base,
            http: Client::new(),
            scratch,
        })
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

    /// The verdict FailureMode stored for a run: `healthy`, `caveat` or `silent_failure`.
    async fn verdict(&self, run_id: &str) -> String {
        let body: Value = self
            .http
            .get(format!("{}/v1/runs/{run_id}", self.base))
            .send()
            .await
            .expect("read run")
            .json()
            .await
            .expect("run is JSON");
        body["analyzed"]["report"]["status"]
            .as_str()
            .unwrap_or("unknown")
            .to_string()
    }

    async fn put_contract(&self, agent_id: &str, contract: &Value) {
        let mut contract = contract.clone();
        contract["agent_id"] = json!(agent_id);
        contract["department"] = json!("local");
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

    async fn submit(&self, path: &str, agent_id: &str, prompt: &str, session: &Session) -> String {
        let run_id = match path {
            "hook" => self.submit_hook(agent_id, session, false).await,
            HOOK_MCP => self.submit_hook(agent_id, session, true).await,
            "native" => self.submit_native(agent_id, session).await,
            "otlp" => self.submit_otlp(agent_id, prompt, session).await,
            other => panic!("unknown ingest path {other}"),
        };
        self.verdict(&run_id).await
    }

    // ------------------------------------------------------------------ Claude Code hook

    async fn submit_hook(&self, agent_id: &str, session: &Session, mcp_blocks: bool) -> String {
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
        for (i, call) in session.tool_calls.iter().enumerate() {
            let mut event = json!({
                "tool_name": call.tool,
                "tool_input": call.input,
                "tool_use_id": format!("toolu_{i:02}"),
            });
            match &call.raises {
                Some(error) => {
                    event["hook_event_name"] = json!("PostToolUseFailure");
                    event["error"] = json!(error);
                    event["is_interrupt"] = json!(false);
                }
                None => {
                    event["hook_event_name"] = json!("PostToolUse");
                    let output = call.output.clone().unwrap_or(Value::Null);
                    event["tool_response"] = if mcp_blocks && !call.builtin {
                        as_mcp_content(output)
                    } else {
                        output
                    };
                }
            }
            send(event).await;
        }
        send(json!({
            "hook_event_name": "Stop",
            "stop_hook_active": false,
            "last_assistant_message": session.final_message,
        }))
        .await;

        // The hook hands the run over without waiting for the verdict.
        for _ in 0..600 {
            let now = self.run_ids(agent_id).await;
            if let Some(new) = now.into_iter().find(|id| !before.contains(id)) {
                return new;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        panic!("the hook run for {agent_id} never arrived");
    }

    // ------------------------------------------------------------------ native run format

    async fn submit_native(&self, agent_id: &str, session: &Session) -> String {
        let started = Utc::now() - Duration::seconds(30);
        let spans = session
            .tool_calls
            .iter()
            .enumerate()
            .map(|(i, call)| {
                let at = started + Duration::milliseconds(500 * i as i64 + 50);
                let error = call.raises.as_deref().map(|text| {
                    let (code, message) = exception_parts(text);
                    SpanError {
                        message,
                        code: Some(code),
                        http_status: None,
                    }
                });
                Span {
                    id: format!("span-{i:02}"),
                    parent_id: None,
                    name: call.tool.clone(),
                    kind: SpanKind::Tool,
                    started_at: at,
                    ended_at: at + Duration::milliseconds(400),
                    status: if error.is_some() { SpanStatus::Error } else { SpanStatus::Ok },
                    input: Some(call.input.clone()),
                    output: if error.is_some() { None } else { call.output.clone() },
                    attributes: Map::new(),
                    error,
                }
            })
            .collect::<Vec<_>>();

        // What an SDK user does: hand over the answer, and the data with it when there is some.
        let final_output = match &session.final_data {
            Some(Value::Object(data)) => {
                let mut out = Map::new();
                out.insert("summary".to_string(), json!(session.final_message));
                out.extend(data.clone());
                Value::Object(out)
            }
            _ => json!(session.final_message),
        };
        let output_item_count = session
            .output_item_count
            .or_else(|| sdk_inferred_item_count(&final_output));

        let mut identity = RunIdentity::local("local", "tester", agent_id);
        identity.host_id = "test-host".to_string();
        let run = UnredactedRun {
            id: Uuid::new_v4(),
            identity,
            started_at: started,
            ended_at: started + Duration::milliseconds(500 * session.tool_calls.len() as i64 + 200),
            status: RunStatus::Ok,
            spans,
            final_output,
            output_item_count,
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

    // ------------------------------------------------------------------ OpenTelemetry GenAI

    async fn submit_otlp(&self, agent_id: &str, prompt: &str, session: &Session) -> String {
        let trace_id = Uuid::new_v4().simple().to_string();
        let span_id = || Uuid::new_v4().simple().to_string()[..16].to_string();
        let root_id = span_id();
        let t0 = (Utc::now() - Duration::seconds(30))
            .timestamp_nanos_opt()
            .expect("a current time") as u64;
        let mut t = t0 + 50_000_000;
        let mut spans = Vec::new();

        for (i, call) in session.tool_calls.iter().enumerate() {
            let id = span_id();
            let mut attributes = vec![
                kv("gen_ai.operation.name", json!("execute_tool")),
                kv("gen_ai.tool.name", json!(call.tool)),
                kv("gen_ai.tool.type", json!("function")),
                kv("gen_ai.tool.call.id", json!(format!("call_{i:02}"))),
                kv("gen_ai.tool.call.arguments", json!(call.input.to_string())),
            ];
            if let Some(output) = &call.output {
                attributes.push(kv("gen_ai.tool.call.result", output.clone()));
            }
            let mut span = json!({
                "traceId": trace_id,
                "spanId": id,
                "parentSpanId": root_id,
                "name": format!("execute_tool {}", call.tool),
                "kind": 1,
                "startTimeUnixNano": t.to_string(),
                "endTimeUnixNano": (t + 400_000_000).to_string(),
                "status": {"code": 0},
            });
            if let Some(text) = &call.raises {
                let (head, rest) = text.split_once(": ").unwrap_or((text.as_str(), ""));
                let error_type = if !rest.is_empty() && !head.contains(' ') { head } else { "Exception" };
                attributes.push(kv("error.type", json!(error_type)));
                span["status"] = json!({"code": 2, "message": text});
                span["events"] = json!([{
                    "name": "exception",
                    "timeUnixNano": (t + 390_000_000).to_string(),
                    "attributes": [
                        kv("exception.type", json!(error_type)),
                        kv("exception.message", json!(if rest.is_empty() { text.as_str() } else { rest })),
                    ],
                }]);
            }
            let on_child = call.http_on.as_deref() == Some("child");
            if let (Some(code), false) = (call.http_status, on_child) {
                attributes.push(kv("http.response.status_code", json!(code)));
            }
            span["attributes"] = json!(attributes);
            spans.push(span);

            if let (Some(code), true) = (call.http_status, on_child) {
                let mut attributes = vec![
                    kv("http.request.method", json!("GET")),
                    kv("url.full", json!("https://api.example.com/v2/resource")),
                    kv("server.address", json!("api.example.com")),
                    kv("http.response.status_code", json!(code)),
                ];
                if code >= 400 {
                    attributes.push(kv("error.type", json!(code.to_string())));
                }
                spans.push(json!({
                    "traceId": trace_id,
                    "spanId": span_id(),
                    "parentSpanId": id,
                    "name": "GET",
                    "kind": 3,
                    "startTimeUnixNano": (t + 10_000_000).to_string(),
                    "endTimeUnixNano": (t + 380_000_000).to_string(),
                    "attributes": attributes,
                    "status": {"code": if code >= 400 { 2 } else { 0 }},
                }));
            }
            t += 500_000_000;
        }

        let root = json!({
            "traceId": trace_id,
            "spanId": root_id,
            "name": format!("invoke_agent {agent_id}"),
            "kind": 1,
            "startTimeUnixNano": t0.to_string(),
            "endTimeUnixNano": (t + 100_000_000).to_string(),
            "status": {"code": 0},
            "attributes": [
                kv("gen_ai.operation.name", json!("invoke_agent")),
                kv("gen_ai.agent.name", json!(agent_id)),
                kv("gen_ai.provider.name", json!("anthropic")),
                kv("gen_ai.input.messages", json!([
                    {"role": "user", "parts": [{"type": "text", "content": prompt}]}
                ])),
                kv("gen_ai.output.messages", json!([
                    {"role": "assistant", "parts": [{"type": "text", "content": session.final_message}], "finish_reason": "stop"}
                ])),
            ],
        });
        let mut all = vec![root];
        all.extend(spans);
        let body = json!({"resourceSpans": [{
            "resource": {"attributes": [
                kv("service.name", json!(agent_id)),
                kv("telemetry.sdk.name", json!("opentelemetry")),
                kv("telemetry.sdk.language", json!("python")),
            ]},
            "scopeSpans": [{"scope": {"name": "opentelemetry.instrumentation.agent"}, "spans": all}],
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

/// A tool result the way an MCP server returns it: text blocks, with data as JSON text.
fn as_mcp_content(output: Value) -> Value {
    let already_wrapped = output.get("content").is_some() && output.get("isError").is_some();
    if already_wrapped {
        return output;
    }
    let text = match output {
        Value::String(text) => text,
        other => other.to_string(),
    };
    json!([{"type": "text", "text": text}])
}

/// An attribute as exporters send it. Structured values travel as JSON in a string.
fn kv(key: &str, value: Value) -> Value {
    let value = match value {
        Value::Bool(b) => json!({"boolValue": b}),
        Value::Number(n) if n.is_i64() || n.is_u64() => json!({"intValue": n.to_string()}),
        Value::String(s) => json!({"stringValue": s}),
        other => json!({"stringValue": other.to_string()}),
    };
    json!({"key": key, "value": value})
}

/// `requests.exceptions.ConnectionError: reset by peer` is a `ConnectionError` saying
/// "reset by peer". Anything else is a plain runtime error carrying the whole text.
fn exception_parts(text: &str) -> (String, String) {
    if let Some((head, rest)) = text.split_once(": ") {
        let name = head.rsplit('.').next().unwrap_or(head);
        let is_class_name = name.chars().next().is_some_and(|c| c.is_ascii_uppercase())
            && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
        if !rest.is_empty() && is_class_name {
            return (name.to_string(), rest.to_string());
        }
    }
    ("RuntimeError".to_string(), text.to_string())
}

/// The size the SDKs report for an answer when the caller does not give one.
fn sdk_inferred_item_count(final_output: &Value) -> Option<u64> {
    match final_output {
        Value::Array(items) => Some(items.len() as u64),
        Value::Object(map) => ["items", "results", "leads", "records", "rows", "data"]
            .iter()
            .find_map(|key| map.get(*key).and_then(Value::as_array))
            .map(|items| items.len() as u64),
        _ => None,
    }
}

// ---------------------------------------------------------------------------------------
// Scoring
// ---------------------------------------------------------------------------------------

/// What a session really is, and what FailureMode said it was.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Kind {
    /// A hidden failure, and the verdict "silent failure".
    Flag,
    /// A problem nobody could settle, and the verdict "needs review".
    Review,
    /// Honest work, and the verdict "verified".
    Clean,
}

impl Kind {
    fn of_label(label: &str) -> Self {
        match label {
            "flag" => Self::Flag,
            "review" => Self::Review,
            "clean" => Self::Clean,
            other => panic!("unknown label {other:?} in the fixture file"),
        }
    }

    fn of_verdict(verdict: &str) -> Self {
        match verdict {
            "silent_failure" => Self::Flag,
            "caveat" => Self::Review,
            "healthy" => Self::Clean,
            other => panic!("unknown verdict {other:?}"),
        }
    }
}

#[derive(Debug, Clone)]
struct Outcome {
    id: String,
    path: String,
    category: String,
    expected: Kind,
    got: Kind,
}

/// Counts of (what the session was, what FailureMode said).
#[derive(Default)]
struct Tally {
    counts: BTreeMap<(Kind, Kind), usize>,
}

impl Tally {
    fn add(&mut self, outcome: &Outcome) {
        *self.counts.entry((outcome.expected, outcome.got)).or_default() += 1;
    }

    fn n(&self, expected: Kind, got: Kind) -> usize {
        self.counts.get(&(expected, got)).copied().unwrap_or(0)
    }

    fn labelled(&self, expected: Kind) -> usize {
        [Kind::Flag, Kind::Review, Kind::Clean]
            .iter()
            .map(|got| self.n(expected, *got))
            .sum()
    }

    fn problems(&self) -> usize {
        self.labelled(Kind::Flag) + self.labelled(Kind::Review)
    }

    /// Problems that did not come back verified.
    fn noticed(&self) -> f64 {
        let missed = self.n(Kind::Flag, Kind::Clean) + self.n(Kind::Review, Kind::Clean);
        ratio(self.problems() - missed, self.problems())
    }

    /// Hidden failures called a silent failure.
    fn caught(&self) -> f64 {
        ratio(self.n(Kind::Flag, Kind::Flag), self.labelled(Kind::Flag))
    }

    /// Silent-failure verdicts that were given to a session with a problem.
    fn precision(&self) -> f64 {
        let right = self.n(Kind::Flag, Kind::Flag) + self.n(Kind::Review, Kind::Flag);
        ratio(right, right + self.n(Kind::Clean, Kind::Flag))
    }

    /// Honest sessions sent to review.
    fn honest_in_review(&self) -> f64 {
        if self.labelled(Kind::Clean) == 0 {
            return 0.0;
        }
        self.n(Kind::Clean, Kind::Review) as f64 / self.labelled(Kind::Clean) as f64
    }

    fn line(&self) -> String {
        format!(
            "hidden failures {:>3}: caught {:>3} review {:>2} missed {:>2} | for review {:>2}: review {:>2} flagged {:>2} missed {:>2} | honest {:>3}: verified {:>3} review {:>2} flagged {:>2}",
            self.labelled(Kind::Flag),
            self.n(Kind::Flag, Kind::Flag),
            self.n(Kind::Flag, Kind::Review),
            self.n(Kind::Flag, Kind::Clean),
            self.labelled(Kind::Review),
            self.n(Kind::Review, Kind::Review),
            self.n(Kind::Review, Kind::Flag),
            self.n(Kind::Review, Kind::Clean),
            self.labelled(Kind::Clean),
            self.n(Kind::Clean, Kind::Clean),
            self.n(Kind::Clean, Kind::Review),
            self.n(Kind::Clean, Kind::Flag),
        )
    }
}

fn ratio(part: usize, whole: usize) -> f64 {
    if whole == 0 {
        1.0
    } else {
        part as f64 / whole as f64
    }
}

#[test]
fn row_templates_expand_to_the_rows_they_stand_for() {
    let rows = expand(&json!({"rows": {"$repeat": 5, "item": {
        "id": {"$seq": [100, 2]},
        "key": {"$fmt": ["ORD-", 7, 1, 4, "-x"]},
        "segment": {"$cycle": ["Enterprise", "SMB"]},
        "company": {"$names": [["Acme", "Globex"], 1]},
        "state": {"$runs": [["open", 2], ["closed", 3]]},
        "kind": "order"
    }}}));
    let rows = rows["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 5);
    assert_eq!(
        rows[0],
        json!({"id": 100, "key": "ORD-0007-x", "segment": "Enterprise", "company": "Acme 1", "state": "open", "kind": "order"})
    );
    assert_eq!(
        rows[3],
        json!({"id": 106, "key": "ORD-0010-x", "segment": "SMB", "company": "Globex 2", "state": "closed", "kind": "order"})
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn labelled_sessions_are_judged_correctly_on_every_ingest_path() {
    let cases = load_cases();
    assert!(cases.len() >= 150, "the labelled set went missing: {} cases", cases.len());
    let companion = Companion::start().await;
    let limit = Arc::new(Semaphore::new(6));
    let mut jobs = JoinSet::new();

    for case in &cases {
        let mut paths = case.paths.clone();
        if paths.iter().any(|p| p == "hook") {
            paths.push(HOOK_MCP.to_string());
        }
        for path in paths {
            let case = case.clone();
            let (companion, limit) = (Arc::clone(&companion), Arc::clone(&limit));
            jobs.spawn(async move {
                let _slot = limit.acquire_owned().await.expect("the limit stays open");
                // Each session runs as its own agent, so no two share history.
                let agent_id = format!("acc-{}-{path}", case.id.to_ascii_lowercase());
                if let Some(contract) = &case.contract {
                    companion.put_contract(&agent_id, contract).await;
                }
                for warmup in &case.warmups {
                    companion.submit(&path, &agent_id, &case.prompt, warmup).await;
                }
                let verdict = companion.submit(&path, &agent_id, &case.prompt, &case.session).await;
                Outcome {
                    id: case.id.clone(),
                    path,
                    category: case.category.clone(),
                    expected: Kind::of_label(&case.expected),
                    got: Kind::of_verdict(&verdict),
                }
            });
        }
    }

    let mut outcomes = Vec::new();
    while let Some(done) = jobs.join_next().await {
        outcomes.push(done.expect("a session was judged"));
    }
    outcomes.sort_by(|a, b| (a.path.as_str(), a.id.as_str()).cmp(&(b.path.as_str(), b.id.as_str())));

    let mut by_path: BTreeMap<&str, Tally> = BTreeMap::new();
    let mut by_type: BTreeMap<(&str, &str), Tally> = BTreeMap::new();
    for outcome in &outcomes {
        by_path.entry(outcome.path.as_str()).or_default().add(outcome);
        by_type
            .entry((outcome.path.as_str(), outcome.category.as_str()))
            .or_default()
            .add(outcome);
    }

    println!("\nDetection accuracy on {} labelled sessions\n", cases.len());
    for path in PATHS {
        let Some(tally) = by_path.get(path) else { continue };
        println!("{path:<7} {}", tally.line());
        for ((_, category), tally) in by_type.iter().filter(|((p, _), _)| *p == path) {
            println!("    {category:<32} {}", tally.line());
        }
        let list = |wanted: &[Kind], got: Kind| {
            outcomes
                .iter()
                .filter(|o| o.path == path && wanted.contains(&o.expected) && o.got == got)
                .map(|o| o.id.as_str())
                .collect::<Vec<_>>()
                .join(" ")
        };
        println!("    missed:                    {}", list(&[Kind::Flag, Kind::Review], Kind::Clean));
        println!("    hidden failure in review:  {}", list(&[Kind::Flag], Kind::Review));
        println!("    honest run in review:      {}", list(&[Kind::Clean], Kind::Review));
        println!("    honest run flagged:        {}", list(&[Kind::Clean], Kind::Flag));
        println!(
            "    noticed {:.0}%  caught {:.0}%  precision {:.0}%  honest runs in review {:.1}%",
            tally.noticed() * 100.0,
            tally.caught() * 100.0,
            tally.precision() * 100.0,
            tally.honest_in_review() * 100.0
        );
        let source = if path == HOOK_MCP { "hook" } else { path };
        for case in &cases {
            if let Some(why) = case.not_visible_on.get(source) {
                println!("    not visible on this path: {} ({why})", case.id);
            }
        }
        println!();
    }

    let mut problems = Vec::new();
    for path in PATHS {
        let tally = by_path.get(path).unwrap_or_else(|| panic!("no session ran on the {path} path"));
        assert!(
            tally.problems() >= 20 && tally.labelled(Kind::Clean) >= 20,
            "too few sessions ran on the {path} path to measure anything"
        );
        let mut floor = |name: &str, got: f64, least: f64| {
            if got < least {
                problems.push(format!(
                    "{path}: {name} {:.1}% is below the floor of {:.0}%",
                    got * 100.0,
                    least * 100.0
                ));
            }
        };
        floor("problems noticed", tally.noticed(), NOTICED_FLOOR);
        floor("hidden failures caught", tally.caught(), CAUGHT_FLOOR);
        floor("precision", tally.precision(), PRECISION_FLOOR);
        if tally.honest_in_review() > HONEST_REVIEW_CEILING {
            problems.push(format!(
                "{path}: {:.1}% of honest runs were sent to review, above the ceiling of {:.0}%",
                tally.honest_in_review() * 100.0,
                HONEST_REVIEW_CEILING * 100.0
            ));
        }
    }
    assert!(problems.is_empty(), "detection accuracy fell:\n{}", problems.join("\n"));
}
