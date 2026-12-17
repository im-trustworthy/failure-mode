//! The Anthropic critic against a local stub server. No test here calls the real API.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::Duration as ChronoDuration;
use fm_core::{
    ContractInvariants, CriticPolicy, CriticVerdict, DataClassification, DeploymentMode,
    FailureCode, MissionContract, RedactedRun, RedactionSummary, RiskTier, RunIdentity, RunStatus,
    Tier1Result, UnredactedRun, VerdictStatus,
};
use fm_critic::{
    combine_with_rule_check, AnthropicProvider, CriticError, CriticProvider, CriticWorker,
    DeterministicReplayProvider, ANTHROPIC_API_VERSION,
};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const KEY: &str = "sk-ant-test-0123456789abcdef";

#[derive(Clone)]
struct Reply {
    status: &'static str,
    headers: Vec<(&'static str, String)>,
    body: String,
    delay: Duration,
}

fn reply(status: &'static str, body: impl Into<String>) -> Reply {
    Reply {
        status,
        headers: Vec::new(),
        body: body.into(),
        delay: Duration::ZERO,
    }
}

#[derive(Debug, Clone)]
struct Seen {
    path: String,
    headers: HashMap<String, String>,
    body: Value,
}

/// Answers each connection with the next scripted reply (the last one repeats) and records
/// every request.
async fn stub(replies: Vec<Reply>) -> (String, Arc<Mutex<Vec<Seen>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&seen);
    tokio::spawn(async move {
        let mut n = 0usize;
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            let r = replies[n.min(replies.len() - 1)].clone();
            n += 1;
            let log = Arc::clone(&log);
            tokio::spawn(async move {
                let mut raw = Vec::new();
                let mut chunk = [0u8; 8192];
                let header_end = loop {
                    let k = socket.read(&mut chunk).await.unwrap_or(0);
                    if k == 0 {
                        return;
                    }
                    raw.extend_from_slice(&chunk[..k]);
                    if let Some(p) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                        break p + 4;
                    }
                };
                let head = String::from_utf8_lossy(&raw[..header_end]).to_string();
                let mut lines = head.split("\r\n");
                let path = lines
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or_default()
                    .to_string();
                let mut headers = HashMap::new();
                for line in lines {
                    if let Some((k, v)) = line.split_once(':') {
                        headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
                    }
                }
                let len: usize = headers
                    .get("content-length")
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(0);
                while raw.len() - header_end < len {
                    let k = socket.read(&mut chunk).await.unwrap_or(0);
                    if k == 0 {
                        break;
                    }
                    raw.extend_from_slice(&chunk[..k]);
                }
                let body = serde_json::from_slice(&raw[header_end..header_end + len])
                    .unwrap_or(Value::Null);
                log.lock().unwrap().push(Seen {
                    path,
                    headers,
                    body,
                });
                tokio::time::sleep(r.delay).await;
                let mut extra = String::new();
                for (k, v) in &r.headers {
                    extra.push_str(&format!("{k}: {v}\r\n"));
                }
                let resp = format!(
                    "HTTP/1.1 {}\r\nContent-Type: application/json\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{}",
                    r.status,
                    r.body.len(),
                    r.body
                );
                let _ = socket.write_all(resp.as_bytes()).await;
                let _ = socket.shutdown().await;
            });
        }
    });
    (format!("http://{addr}"), seen)
}

fn message(stop_reason: &str, text: &str) -> String {
    json!({
        "id": "msg_test",
        "type": "message",
        "role": "assistant",
        "model": "claude-haiku-5-5",
        "content": [
            {"type": "thinking", "thinking": "", "signature": "sig"},
            {"type": "text", "text": text}
        ],
        "stop_reason": stop_reason,
        "usage": {"input_tokens": 1200, "output_tokens": 80}
    })
    .to_string()
}

fn verdict_text(status: &str) -> String {
    json!({
        "status": status,
        "failure_codes": if status == "healthy" { json!([]) } else { json!(["SWALLOWED_TOOL_ERROR"]) },
        "confidence": 0.8,
        "operator_summary": "summary",
        "engineering_diagnosis": "diagnosis",
        "offending_span_ids": []
    })
    .to_string()
}

fn api_error(kind: &str, msg: &str) -> String {
    json!({"type": "error", "error": {"type": kind, "message": msg}}).to_string()
}

fn run_with_output(final_output: Value) -> RedactedRun {
    let mut u = UnredactedRun::new(RunIdentity {
        department_id: "revops".to_string(),
        user_id: "analyst-1".to_string(),
        host_id: "host-1".to_string(),
        agent_id: "lead-finder".to_string(),
        deployment_mode: DeploymentMode::Local,
        agent_version: None,
        model: None,
    });
    u.status = RunStatus::Ok;
    u.ended_at = u.started_at + ChronoDuration::milliseconds(500);
    RedactedRun::from_scrubbed(
        u,
        Vec::new(),
        final_output,
        serde_json::Map::new(),
        None,
        RedactionSummary::default(),
    )
}

fn run() -> RedactedRun {
    run_with_output(json!({"items": [1, 2]}))
}

fn contract(mission: &str, classification: DataClassification) -> MissionContract {
    MissionContract {
        agent_id: "lead-finder".to_string(),
        mission: mission.to_string(),
        department: "revops".to_string(),
        risk_tier: RiskTier::High,
        data_classification: classification,
        invariants: ContractInvariants::default(),
        critic_policy: CriticPolicy::Always,
        ..Default::default()
    }
}

fn provider(base: &str) -> AnthropicProvider {
    AnthropicProvider::new(base, KEY, "claude-haiku-5-5", false)
        .with_retry_backoff(Duration::from_millis(10))
}

async fn evaluate(base: &str) -> Result<CriticVerdict, CriticError> {
    provider(base)
        .evaluate(&run(), None, &Tier1Result::healthy())
        .await
}

#[tokio::test]
async fn sends_a_messages_request_the_current_api_accepts() {
    let (base, seen) = stub(vec![reply("200 OK", message("end_turn", &verdict_text("caveat")))]).await;
    let verdict = evaluate(&base).await.expect("verdict");
    assert_eq!(verdict.status, VerdictStatus::Caveat);
    assert_eq!(verdict.failure_codes, vec![FailureCode::SwallowedToolError]);
    assert_eq!(verdict.provider, "anthropic");

    let req = seen.lock().unwrap()[0].clone();
    assert_eq!(req.path, "/v1/messages");
    assert_eq!(req.headers.get("x-api-key").map(String::as_str), Some(KEY));
    assert_eq!(
        req.headers.get("anthropic-version").map(String::as_str),
        Some(ANTHROPIC_API_VERSION)
    );
    assert!(!req.headers.contains_key("authorization"));
    let body = req.body;
    assert_eq!(body["model"], json!("claude-haiku-5-5"));
    assert!(body["max_tokens"].as_u64().unwrap() >= 1024);
    for refused in ["temperature", "top_p", "top_k", "response_format", "thinking"] {
        assert!(body.get(refused).is_none(), "{refused} must not be sent");
    }
    assert_eq!(body.pointer("/output_config/format/type"), Some(&json!("json_schema")));
    let schema = body.pointer("/output_config/format/schema").unwrap();
    assert_eq!(schema["additionalProperties"], json!(false));
    assert!(body["system"].as_str().unwrap().contains("silent-failure critic"));
    assert_eq!(body.pointer("/messages/0/role"), Some(&json!("user")));
    assert!(body
        .pointer("/messages/0/content")
        .and_then(Value::as_str)
        .unwrap()
        .contains("lead-finder"));
}

#[tokio::test]
async fn accepts_a_base_url_that_already_ends_in_v1() {
    let (base, seen) = stub(vec![reply("200 OK", message("end_turn", &verdict_text("healthy")))]).await;
    let verdict = provider(&format!("{base}/v1/"))
        .evaluate(&run(), None, &Tier1Result::healthy())
        .await
        .unwrap();
    assert_eq!(verdict.status, VerdictStatus::Healthy);
    assert_eq!(seen.lock().unwrap()[0].path, "/v1/messages");
}

#[tokio::test]
async fn a_bad_request_or_unknown_model_is_rejected_with_advice_about_the_request() {
    for (status, kind, msg) in [
        ("400 Bad Request", "invalid_request_error", "output_config.format: unsupported"),
        ("404 Not Found", "not_found_error", "model: claude-nope"),
        ("413 Payload Too Large", "request_too_large", "Request exceeds the maximum size"),
    ] {
        let (base, seen) = stub(vec![reply(status, api_error(kind, msg))]).await;
        let err = evaluate(&base).await.expect_err("must fail");
        assert!(matches!(err, CriticError::Rejected(_)), "{status}: {err:?}");
        assert!(err.to_string().contains(msg));
        assert!(err.next_step().contains("--critic-model"));
        assert!(!err.next_step().contains("network"));
        assert_eq!(seen.lock().unwrap().len(), 1, "{status} is not retried");
    }
}

#[tokio::test]
async fn a_refused_key_says_to_check_the_key() {
    for status in ["401 Unauthorized", "403 Forbidden"] {
        let (base, seen) = stub(vec![reply(
            status,
            api_error("authentication_error", "invalid x-api-key"),
        )])
        .await;
        let err = evaluate(&base).await.expect_err("must fail");
        assert!(matches!(err, CriticError::Auth(_)), "{status}: {err:?}");
        assert!(err.next_step().contains("API key"));
        assert_eq!(seen.lock().unwrap().len(), 1);
    }
}

#[tokio::test]
async fn rate_limits_wait_for_retry_after_then_succeed() {
    let mut limited = reply("429 Too Many Requests", api_error("rate_limit_error", "slow down"));
    limited.headers.push(("retry-after", "0".to_string()));
    let (base, seen) = stub(vec![
        limited,
        reply("200 OK", message("end_turn", &verdict_text("healthy"))),
    ])
    .await;
    let verdict = evaluate(&base).await.expect("second attempt answers");
    assert_eq!(verdict.status, VerdictStatus::Healthy);
    assert_eq!(seen.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn retry_after_is_honoured() {
    let mut limited = reply("429 Too Many Requests", api_error("rate_limit_error", "slow down"));
    limited.headers.push(("retry-after", "1".to_string()));
    let (base, _seen) = stub(vec![
        limited,
        reply("200 OK", message("end_turn", &verdict_text("healthy"))),
    ])
    .await;
    let started = std::time::Instant::now();
    evaluate(&base).await.expect("answers");
    assert!(started.elapsed() >= Duration::from_millis(950));
}

#[tokio::test]
async fn still_busy_after_the_retries_is_reported_as_busy() {
    for (status, kind) in [
        ("429 Too Many Requests", "rate_limit_error"),
        ("529 Overloaded", "overloaded_error"),
        ("500 Internal Server Error", "api_error"),
        ("503 Service Unavailable", "api_error"),
    ] {
        let (base, seen) = stub(vec![reply(status, api_error(kind, "busy"))]).await;
        let err = evaluate(&base).await.expect_err("must fail");
        assert!(matches!(err, CriticError::Busy(_)), "{status}: {err:?}");
        assert!(err.to_string().contains("after 3 attempts"));
        assert!(err.next_step().contains("rate limited or overloaded"));
        assert_eq!(seen.lock().unwrap().len(), 3, "{status} is tried three times");
    }
}

#[tokio::test]
async fn an_overload_then_an_answer_succeeds() {
    let (base, seen) = stub(vec![
        reply("529 Overloaded", api_error("overloaded_error", "Overloaded")),
        reply("200 OK", message("end_turn", &verdict_text("silent_failure"))),
    ])
    .await;
    let verdict = evaluate(&base).await.unwrap();
    assert_eq!(verdict.status, VerdictStatus::SilentFailure);
    assert_eq!(seen.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn a_refusal_a_cut_off_answer_and_an_unreadable_answer_are_errors() {
    let (base, _) = stub(vec![reply("200 OK", message("refusal", ""))]).await;
    assert!(matches!(evaluate(&base).await, Err(CriticError::Refused(_))));

    let (base, _) = stub(vec![reply("200 OK", message("max_tokens", "{\"status\": \"hea"))]).await;
    let err = evaluate(&base).await.expect_err("cut off");
    assert!(matches!(err, CriticError::Parse(_)));
    assert!(err.to_string().contains("max_tokens"));

    let (base, _) = stub(vec![reply("200 OK", message("end_turn", "I think it is fine."))]).await;
    assert!(matches!(evaluate(&base).await, Err(CriticError::Parse(_))));

    let (base, _) = stub(vec![reply("200 OK", "<html>gateway</html>")]).await;
    assert!(matches!(evaluate(&base).await, Err(CriticError::Parse(_))));
}

#[tokio::test]
async fn a_slow_api_times_out_as_a_transport_error() {
    let mut slow = reply("200 OK", message("end_turn", &verdict_text("healthy")));
    slow.delay = Duration::from_secs(3);
    let (base, _) = stub(vec![slow]).await;
    let client = reqwest::Client::builder()
        .timeout(Duration::from_millis(300))
        .build()
        .unwrap();
    let err = provider(&base)
        .with_client(client)
        .evaluate(&run(), None, &Tier1Result::healthy())
        .await
        .expect_err("times out");
    assert!(matches!(err, CriticError::Http(_)));
    assert!(err.to_string().contains("timed out"));
}

#[tokio::test]
async fn the_key_never_appears_in_errors_or_debug_output() {
    let echoed = api_error("authentication_error", &format!("invalid x-api-key {KEY}"));
    let (base, _) = stub(vec![reply("401 Unauthorized", echoed)]).await;
    let err = evaluate(&base).await.expect_err("must fail");
    assert!(!err.to_string().contains(KEY));
    assert!(err.to_string().contains("[REDACTED]"));
    assert!(!format!("{:?}", provider(&base)).contains(KEY));
}

#[tokio::test]
async fn a_missing_key_or_model_is_a_configuration_error() {
    let p = AnthropicProvider::new("http://127.0.0.1:9", "", "claude-haiku-5-5", false);
    assert!(matches!(
        p.evaluate(&run(), None, &Tier1Result::healthy()).await,
        Err(CriticError::Config(_))
    ));
    let p = AnthropicProvider::new("http://127.0.0.1:9", KEY, " ", false);
    assert!(matches!(
        p.evaluate(&run(), None, &Tier1Result::healthy()).await,
        Err(CriticError::Config(_))
    ));
}

fn escalated() -> Tier1Result {
    Tier1Result {
        should_escalate_to_critic: true,
        ..Tier1Result::healthy()
    }
}

#[tokio::test]
async fn restricted_runs_stay_on_this_computer_like_other_external_providers() {
    let (base, seen) = stub(vec![reply("200 OK", message("end_turn", &verdict_text("healthy")))]).await;
    let p = provider(&base);
    assert!(!p.is_vpc_local());
    let worker = CriticWorker::new(Arc::new(p))
        .with_local_fallback(Arc::new(DeterministicReplayProvider::new()));
    let verdict = worker
        .evaluate(
            &run(),
            Some(&contract("Audit invoices", DataClassification::Restricted)),
            &escalated(),
        )
        .await
        .unwrap();
    assert_eq!(verdict.provider, "deterministic_replay");
    assert!(seen.lock().unwrap().is_empty(), "nothing sent to the API");

    let vpc = AnthropicProvider::new(base.clone(), KEY, "claude-haiku-5-5", true);
    assert!(vpc.is_vpc_local());
}

fn mixed_segments() -> Value {
    json!({
        "accounts": [
            { "id": "acc-1", "name": "GlobalBank", "segment": "enterprise", "employees": 12000 },
            { "id": "acc-2", "name": "Corner Bakery", "segment": "smb", "employees": 18 },
            { "id": "acc-3", "name": "LaunchPad IO", "segment": "smb", "employees": 9 }
        ]
    })
}

#[tokio::test]
async fn a_model_critic_adds_to_the_rule_check_and_does_not_replace_it() {
    // The model says healthy; the contract's rule check finds non-enterprise accounts.
    let (base, seen) = stub(vec![reply("200 OK", message("end_turn", &verdict_text("healthy")))]).await;
    let worker = CriticWorker::new(Arc::new(provider(&base)));
    let c = contract(
        "Find and return enterprise accounts only for Q4 executive outreach.",
        DataClassification::Standard,
    );
    let run = run_with_output(mixed_segments());

    let rules = DeterministicReplayProvider::new()
        .evaluate(&run, Some(&c), &escalated())
        .await
        .unwrap();
    assert_eq!(rules.status, VerdictStatus::SilentFailure, "rule check flags it");

    let verdict = worker
        .evaluate_if_needed(&run, Some(&c), &escalated())
        .await
        .unwrap()
        .expect("verdict");
    assert_eq!(seen.lock().unwrap().len(), 1, "the model was asked");
    assert_eq!(verdict.status, VerdictStatus::SilentFailure);
    assert!(verdict
        .failure_codes
        .contains(&FailureCode::SemanticConstraintDrift));
    assert_eq!(verdict.provider, "anthropic+deterministic_replay");

    // Without a contract there are no rules to add.
    let alone = worker
        .evaluate_if_needed(&run, None, &escalated())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(alone.provider, "anthropic");
    assert_eq!(alone.status, VerdictStatus::Healthy);
}

#[test]
fn combining_keeps_the_worse_verdict_and_both_explanations() {
    let base = CriticVerdict {
        status: VerdictStatus::Healthy,
        failure_codes: vec![],
        confidence: 0.9,
        operator_summary: "fine".to_string(),
        engineering_diagnosis: "nothing".to_string(),
        offending_span_ids: vec![],
        provider: "anthropic".to_string(),
    };
    let model = CriticVerdict {
        status: VerdictStatus::Caveat,
        failure_codes: vec![FailureCode::SwallowedToolError],
        engineering_diagnosis: "model saw an error".to_string(),
        offending_span_ids: vec!["s1".to_string()],
        ..base.clone()
    };
    let rules = CriticVerdict {
        status: VerdictStatus::SilentFailure,
        failure_codes: vec![FailureCode::SemanticConstraintDrift],
        engineering_diagnosis: "rule broken".to_string(),
        offending_span_ids: vec!["s2".to_string()],
        provider: "deterministic_replay".to_string(),
        ..base.clone()
    };
    let both = combine_with_rule_check(model, rules.clone());
    assert_eq!(both.status, VerdictStatus::SilentFailure);
    assert_eq!(
        both.failure_codes,
        vec![FailureCode::SemanticConstraintDrift, FailureCode::SwallowedToolError]
    );
    assert_eq!(both.offending_span_ids, vec!["s2", "s1"]);
    assert!(both.engineering_diagnosis.contains("rule broken"));
    assert!(both.engineering_diagnosis.contains("model saw an error"));
    assert_eq!(both.provider, "anthropic+deterministic_replay");

    let failed = CriticVerdict {
        status: VerdictStatus::Caveat,
        provider: "anthropic:error".to_string(),
        ..base.clone()
    };
    let healthy_rules = CriticVerdict {
        provider: "deterministic_replay".to_string(),
        ..base
    };
    let kept = combine_with_rule_check(failed, healthy_rules);
    assert_eq!(kept.status, VerdictStatus::Caveat, "a failed model never reads as Verified");
    assert_eq!(kept.provider, "deterministic_replay+anthropic:error");
}

fn chat_completion(text: &str) -> String {
    json!({"id": "chatcmpl-1", "choices": [{"index": 0, "message": {"role": "assistant", "content": text}}]})
        .to_string()
}

#[tokio::test]
async fn openai_compatible_drops_a_refused_field_once_and_remembers_it() {
    let (base, seen) = stub(vec![
        reply(
            "400 Bad Request",
            json!({"error": {"message": "response_format.type: Input should be 'json_schema'"}}).to_string(),
        ),
        reply(
            "400 Bad Request",
            json!({"error": {"message": "temperature: must be 1 for this model"}}).to_string(),
        ),
        reply("200 OK", chat_completion(&verdict_text("healthy"))),
    ])
    .await;
    let p = fm_critic::OpenAiCompatibleProvider::new(base, Some(KEY.to_string()), "m", false);
    let verdict = p.evaluate(&run(), None, &Tier1Result::healthy()).await.unwrap();
    assert_eq!(verdict.status, VerdictStatus::Healthy);
    {
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 3);
        assert!(seen[0].body.get("response_format").is_some());
        assert!(seen[0].body.get("temperature").is_some());
        assert!(seen[1].body.get("response_format").is_none());
        assert!(seen[1].body.get("temperature").is_some());
        assert!(seen[2].body.get("response_format").is_none());
        assert!(seen[2].body.get("temperature").is_none());
    }
    // Later runs go straight to the request the endpoint accepts.
    p.evaluate(&run(), None, &Tier1Result::healthy()).await.unwrap();
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 4);
    assert!(seen[3].body.get("response_format").is_none());
    assert!(seen[3].body.get("temperature").is_none());
}

#[tokio::test]
async fn openai_compatible_does_not_retry_other_bad_requests() {
    let (base, seen) = stub(vec![reply(
        "400 Bad Request",
        json!({"error": {"message": "model not supported"}}).to_string(),
    )])
    .await;
    let p = fm_critic::OpenAiCompatibleProvider::new(base, None, "m", false);
    let err = p.evaluate(&run(), None, &Tier1Result::healthy()).await.unwrap_err();
    assert!(matches!(err, CriticError::Rejected(_)));
    assert!(err.next_step().contains("--critic anthropic"));
    assert_eq!(seen.lock().unwrap().len(), 1);
}
