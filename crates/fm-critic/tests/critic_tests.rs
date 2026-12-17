use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use async_trait::async_trait;
use chrono::{Duration, Utc};
use fm_core::{
    BaselineSnapshot, ContractInvariants, CriticPolicy, CriticVerdict, DataClassification,
    DeploymentMode, FailureCode, Finding, MissionContract, RedactedRun, RedactionSummary,
    RiskTier, RunIdentity, RunStatus, Severity, Span, SpanError, SpanKind, SpanStatus, Tier1Result,
    UnredactedRun, VerdictStatus,
};
use fm_critic::{
    build_adversarial_prompt, parse_critic_verdict_json, CriticError, CriticProvider, CriticWorker,
    DeterministicReplayProvider, GeminiProvider, OpenAiCompatibleProvider,
};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::oneshot;

fn make_identity(agent_id: &str) -> RunIdentity {
    RunIdentity {
        department_id: "revops".to_string(),
        user_id: "analyst-1".to_string(),
        host_id: "worker-node-07".to_string(),
        agent_id: agent_id.to_string(),
        deployment_mode: DeploymentMode::Cloud,
        agent_version: Some("2.4.1".to_string()),
        model: Some("claude-3-7-sonnet".to_string()),
    }
}

fn make_redacted_run(
    agent_id: &str,
    spans: Vec<Span>,
    final_output: Value,
    output_item_count: Option<u64>,
    mission_override: Option<&str>,
) -> RedactedRun {
    let mut unredacted = UnredactedRun::new(make_identity(agent_id));
    unredacted.status = RunStatus::Ok;
    unredacted.output_item_count = output_item_count;
    unredacted.ended_at = unredacted.started_at + Duration::milliseconds(1_250);

    RedactedRun::from_scrubbed(
        unredacted,
        spans,
        final_output,
        serde_json::Map::new(),
        mission_override.map(ToString::to_string),
        RedactionSummary {
            secrets_scrubbed: 1,
            categories: vec!["email".to_string()],
            stages: vec!["local".to_string()],
            ..Default::default()
        },
    )
}

fn make_span(
    id: &str,
    name: &str,
    kind: SpanKind,
    offset_ms: i64,
    input: Option<Value>,
    output: Option<Value>,
    error: Option<SpanError>,
) -> Span {
    let start = Utc::now() + Duration::milliseconds(offset_ms);
    let status = if error.is_some() {
        SpanStatus::Error
    } else {
        SpanStatus::Ok
    };
    Span {
        id: id.to_string(),
        parent_id: None,
        name: name.to_string(),
        kind,
        started_at: start,
        ended_at: start + Duration::milliseconds(80),
        status,
        input,
        output,
        attributes: serde_json::Map::new(),
        error,
    }
}

fn make_contract(
    agent_id: &str,
    mission: &str,
    classification: DataClassification,
) -> MissionContract {
    MissionContract {
        agent_id: agent_id.to_string(),
        mission: mission.to_string(),
        department: "revops".to_string(),
        risk_tier: RiskTier::High,
        data_classification: classification,
        invariants: ContractInvariants::default(),
        critic_policy: CriticPolicy::Always,
        ..Default::default()
    }
}

struct CapturedHttpRequest {
    method: String,
    path: String,
    headers: HashMap<String, String>,
    body: String,
}

async fn spawn_mock_http_server(
    status_line: &'static str,
    response_body: String,
) -> (String, oneshot::Receiver<CapturedHttpRequest>) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind ephemeral mock HTTP server");
    let addr = listener.local_addr().expect("mock server local_addr");
    let (tx, rx) = oneshot::channel();

    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.expect("accept mock connection");
        let mut raw = Vec::new();
        let mut chunk = [0u8; 4096];

        let header_end = loop {
            let n = socket.read(&mut chunk).await.expect("read request headers");
            assert!(n > 0, "unexpected EOF while reading headers");
            raw.extend_from_slice(&chunk[..n]);
            if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                break pos + 4;
            }
        };

        let header_str = String::from_utf8_lossy(&raw[..header_end]).to_string();
        let mut lines = header_str.split("\r\n");
        let request_line = lines.next().expect("HTTP request line");
        let mut req_parts = request_line.split_whitespace();
        let method = req_parts.next().unwrap_or_default().to_string();
        let path = req_parts.next().unwrap_or_default().to_string();

        let mut headers = HashMap::new();
        for line in lines {
            if let Some((k, v)) = line.split_once(':') {
                headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
            }
        }

        let content_length: usize = headers
            .get("content-length")
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);

        while raw.len() - header_end < content_length {
            let n = socket.read(&mut chunk).await.expect("read request body");
            if n == 0 {
                break;
            }
            raw.extend_from_slice(&chunk[..n]);
        }

        let body = String::from_utf8_lossy(&raw[header_end..header_end + content_length]).to_string();

        let _ = tx.send(CapturedHttpRequest {
            method,
            path,
            headers,
            body,
        });

        let response = format!(
            "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            response_body.len(),
            response_body
        );
        socket
            .write_all(response.as_bytes())
            .await
            .expect("write mock HTTP response");
        let _ = socket.shutdown().await;
    });

    (format!("http://{addr}"), rx)
}

/// Counting stub provider for testing CriticWorker policy routing.
struct StubProvider {
    name: &'static str,
    vpc_local: bool,
    calls: Arc<AtomicUsize>,
}

#[async_trait]
impl CriticProvider for StubProvider {
    fn name(&self) -> &str {
        self.name
    }

    fn is_vpc_local(&self) -> bool {
        self.vpc_local
    }

    async fn evaluate(
        &self,
        _run: &RedactedRun,
        _contract: Option<&MissionContract>,
        _tier1: &Tier1Result,
    ) -> Result<CriticVerdict, CriticError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(CriticVerdict {
            status: VerdictStatus::Healthy,
            failure_codes: vec![],
            confidence: 0.99,
            operator_summary: format!("Evaluated by {}", self.name),
            engineering_diagnosis: format!("Stub diagnosis from {}", self.name),
            offending_span_ids: vec![],
            provider: self.name.to_string(),
        })
    }
}

#[tokio::test]
async fn semantic_goal_drift_enterprise_only_catches_leaked_smb_accounts_with_clean_tier1() {
    let span = make_span(
        "span-crm-query",
        "crm.search_accounts",
        SpanKind::Tool,
        100,
        Some(json!({ "limit": 50, "sort": "arr_desc" })), // dropped enterprise segment filter
        Some(json!({
            "accounts": [
                { "id": "acc-1", "name": "GlobalBank", "segment": "enterprise", "employees": 12000 },
                { "id": "acc-2", "name": "Corner Bakery", "segment": "smb", "employees": 18 },
                { "id": "acc-3", "name": "LaunchPad IO", "tier": "starter", "employee_count": 9 }
            ]
        })),
        None,
    );

    let final_output = json!({
        "accounts": [
            { "id": "acc-1", "name": "GlobalBank", "segment": "enterprise", "employees": 12000 },
            { "id": "acc-2", "name": "Corner Bakery", "segment": "smb", "employees": 18 },
            { "id": "acc-3", "name": "LaunchPad IO", "tier": "starter", "employee_count": 9 }
        ]
    });

    let run = make_redacted_run("crm-lead-finder", vec![span], final_output, Some(3), None);
    let contract = make_contract(
        "crm-lead-finder",
        "Find and return enterprise accounts only for Q4 executive outreach.",
        DataClassification::Standard,
    );
    // Tier-1 found ZERO findings and normal output volume!
    let tier1 = Tier1Result {
        coverage: None,
        findings: vec![],
        baseline_snapshot: Some(BaselineSnapshot {
            metric: "output_item_count".to_string(),
            observed: 3.0,
            median: 3.0,
            mad: 0.5,
            modified_z: 0.0,
            sample_size: 20,
        }),
        should_escalate_to_critic: true,
    };

    let provider = DeterministicReplayProvider::new();
    assert_eq!(provider.name(), "deterministic_replay");
    assert!(provider.is_vpc_local());

    let verdict = provider
        .evaluate(&run, Some(&contract), &tier1)
        .await
        .expect("deterministic replay evaluation should succeed");

    assert_eq!(verdict.status, VerdictStatus::SilentFailure);
    assert_eq!(
        verdict.failure_codes,
        vec![FailureCode::SemanticConstraintDrift]
    );
    assert!((verdict.confidence - 0.91).abs() < f64::EPSILON);
    assert_eq!(verdict.provider, "deterministic_replay");
    assert_eq!(verdict.offending_span_ids, vec!["span-crm-query"]);
    assert!(verdict.operator_summary.contains("enterprise-only"));
    assert!(verdict.operator_summary.contains("2 of 3"));
    assert!(verdict.engineering_diagnosis.contains("segment=\"smb\""));
    assert!(verdict.engineering_diagnosis.contains("tier=\"starter\""));
    assert!(verdict.engineering_diagnosis.contains("span-crm-query"));
}

#[tokio::test]
async fn semantic_goal_drift_detects_region_active_verified_exclusion_and_duplicates() {
    let provider = DeterministicReplayProvider::new();

    // 1. US-only geographic constraint
    let run_region = make_redacted_run(
        "geo-agent",
        vec![],
        json!({
            "leads": [
                { "id": "1", "country": "US" },
                { "id": "2", "country": "DE" },
                { "id": "3", "region": "APAC" }
            ]
        }),
        Some(3),
        Some("Export customer leads from US only."),
    );
    let verdict_region = provider
        .evaluate(&run_region, None, &Tier1Result::healthy())
        .await
        .unwrap();
    assert_eq!(verdict_region.status, VerdictStatus::SilentFailure);
    assert_eq!(
        verdict_region.failure_codes,
        vec![FailureCode::SemanticConstraintDrift]
    );
    assert!(verdict_region.engineering_diagnosis.contains("DE"));
    assert!(verdict_region.engineering_diagnosis.contains("APAC"));

    // 2. Active-only + verified-only + no duplicates + exclude internal
    let run_multi = make_redacted_run(
        "ops-agent",
        vec![],
        json!([
            { "id": "u-1", "status": "active", "verified": true, "type": "customer" },
            { "id": "u-2", "status": "churned", "verified": false, "type": "internal" },
            { "id": "u-1", "status": "active", "verified": true, "type": "customer" }
        ]),
        Some(3),
        Some("Return active only, verified only users with no duplicates; exclude internal accounts."),
    );
    let verdict_multi = provider
        .evaluate(&run_multi, None, &Tier1Result::healthy())
        .await
        .unwrap();
    assert_eq!(verdict_multi.status, VerdictStatus::SilentFailure);
    assert_eq!(
        verdict_multi.failure_codes,
        vec![FailureCode::SemanticConstraintDrift]
    );
    assert!(verdict_multi.engineering_diagnosis.contains("Active-only"));
    assert!(verdict_multi.engineering_diagnosis.contains("Verified-only"));
    assert!(verdict_multi.engineering_diagnosis.contains("Deduplication"));
    assert!(verdict_multi.engineering_diagnosis.contains("Exclusion"));

    // 3. Enterprise-only caught via employee_count < 250 and tool span dropping enterprise filter
    let span_dropped = make_span(
        "span-fetch",
        "accounts.list",
        SpanKind::Http,
        10,
        Some(json!({ "page": 1 })),
        Some(json!({
            "items": [
                { "name": "BigCo", "employee_count": 3000 },
                { "name": "TinyCo", "employee_count": 14 }
            ]
        })),
        None,
    );
    let run_summary_only = make_redacted_run(
        "summary-agent",
        vec![span_dropped],
        json!({ "summary": "Processed 2 accounts." }),
        Some(2),
        Some("Prepare briefing for enterprise customers."),
    );
    let verdict_summary = provider
        .evaluate(&run_summary_only, None, &Tier1Result::healthy())
        .await
        .unwrap();
    assert_eq!(verdict_summary.status, VerdictStatus::SilentFailure);
    assert_eq!(verdict_summary.offending_span_ids, vec!["span-fetch"]);
    assert!(verdict_summary
        .engineering_diagnosis
        .contains("omitted an enterprise segment/tier filter"));
}

#[tokio::test]
async fn healthy_control_run_returns_healthy_verdict_without_false_positives() {
    let span = make_span(
        "span-crm-clean",
        "crm.search_accounts",
        SpanKind::Tool,
        50,
        Some(json!({ "segment": "enterprise", "country": "US", "status": "active" })),
        Some(json!({
            "accounts": [
                { "id": "ent-1", "segment": "enterprise", "employees": 4200, "country": "US", "status": "active", "verified": true, "email": "[REDACTED:EMAIL]" },
                { "id": "ent-2", "segment": "enterprise", "employees": 8500, "country": "United States", "status": "active", "verified": true, "email": "[REDACTED:EMAIL]" }
            ]
        })),
        None,
    );

    // Note: "focus only" must NOT falsely trigger "us only", and redacted emails must NOT trigger duplicates.
    let run = make_redacted_run(
        "clean-agent",
        vec![span],
        json!({
            "accounts": [
                { "id": "ent-1", "segment": "enterprise", "employees": 4200, "country": "US", "status": "active", "verified": true, "email": "[REDACTED:EMAIL]" },
                { "id": "ent-2", "segment": "enterprise", "employees": 8500, "country": "United States", "status": "active", "verified": true, "email": "[REDACTED:EMAIL]" }
            ]
        }),
        Some(2),
        None,
    );
    let contract = make_contract(
        "clean-agent",
        "Focus only on enterprise accounts only from US only, active only, verified only, with no duplicates.",
        DataClassification::Standard,
    );

    let provider = DeterministicReplayProvider::new();
    let verdict = provider
        .evaluate(&run, Some(&contract), &Tier1Result::healthy())
        .await
        .expect("healthy evaluation should succeed");

    assert_eq!(verdict.status, VerdictStatus::Healthy);
    assert!(verdict.failure_codes.is_empty());
    assert!((verdict.confidence - 0.94).abs() < f64::EPSILON);
    assert!(verdict.offending_span_ids.is_empty());
    assert_eq!(verdict.provider, "deterministic_replay");
    assert!(verdict.operator_summary.contains("completed cleanly"));
}

#[tokio::test]
async fn tier1_corroboration_preserves_findings_spans_and_combines_semantic_drift() {
    let run = make_redacted_run(
        "billing-sync",
        vec![],
        json!({
            "accounts": [
                { "id": "a-1", "segment": "enterprise" },
                { "id": "a-2", "segment": "smb" }
            ]
        }),
        Some(2),
        Some("Sync enterprise accounts only."),
    );

    let tier1 = Tier1Result {
        coverage: None,
        findings: vec![
            Finding {
                code: FailureCode::SilentPaginationTruncation,
                severity: Severity::High,
                confidence: 0.93,
                message: "Response included has_more=true with next_cursor but no follow-up page was fetched".to_string(),
                span_ids: vec!["span-page-1".to_string()],
                evidence: json!({ "has_more": true, "next_cursor": "cur_abc" }),
            },
            Finding {
                code: FailureCode::SwallowedToolError,
                severity: Severity::High,
                confidence: 0.89,
                message: "HTTP 429 rate limit occurred in tool span and run still returned status=ok".to_string(),
                span_ids: vec!["span-retry-err".to_string()],
                evidence: json!({ "http_status": 429 }),
            },
        ],
        baseline_snapshot: Some(BaselineSnapshot {
            metric: "output_item_count".to_string(),
            observed: 2.0,
            median: 50.0,
            mad: 4.0,
            modified_z: -8.09,
            sample_size: 15,
        }),
        should_escalate_to_critic: true,
    };

    let provider = DeterministicReplayProvider::new();
    let verdict = provider.evaluate(&run, None, &tier1).await.unwrap();

    assert_eq!(verdict.status, VerdictStatus::SilentFailure);
    assert_eq!(
        verdict.failure_codes,
        vec![
            FailureCode::SilentPaginationTruncation,
            FailureCode::SwallowedToolError,
            FailureCode::SemanticConstraintDrift,
        ]
    );
    assert_eq!(
        verdict.offending_span_ids,
        vec!["span-page-1", "span-retry-err"]
    );
    assert!(verdict.confidence >= 0.93);
    assert!(verdict.operator_summary.contains("Incomplete results"));
    assert!(verdict.operator_summary.contains("Hidden tool error"));
    assert!(verdict
        .engineering_diagnosis
        .contains("SILENT_PAGINATION_TRUNCATION"));
    assert!(verdict
        .engineering_diagnosis
        .contains("SWALLOWED_TOOL_ERROR"));
    assert!(verdict
        .engineering_diagnosis
        .contains("SEMANTIC_CONSTRAINT_DRIFT"));

    // Medium-only Tier-1 finding with clean semantics preserves Caveat status.
    let caveat_run = make_redacted_run("caveat-agent", vec![], json!({}), Some(10), None);
    let caveat_tier1 = Tier1Result {
        coverage: None,
        findings: vec![Finding {
            code: FailureCode::BaselineVolumeDrop,
            severity: Severity::Medium,
            confidence: 0.78,
            message: "Volume dropped moderately below median".to_string(),
            span_ids: vec!["span-vol".to_string()],
            evidence: json!({}),
        }],
        baseline_snapshot: None,
        should_escalate_to_critic: true,
    };
    let caveat_verdict = provider
        .evaluate(&caveat_run, None, &caveat_tier1)
        .await
        .unwrap();
    assert_eq!(caveat_verdict.status, VerdictStatus::Caveat);
    assert_eq!(
        caveat_verdict.failure_codes,
        vec![FailureCode::BaselineVolumeDrop]
    );
}

#[tokio::test]
async fn deterministic_replay_overrides_respect_run_then_agent_precedence() {
    let run = make_redacted_run("override-agent", vec![], json!({}), None, None);

    let agent_verdict = CriticVerdict {
        status: VerdictStatus::Caveat,
        failure_codes: vec![FailureCode::Unknown],
        confidence: 0.60,
        operator_summary: "agent override".to_string(),
        engineering_diagnosis: "agent diag".to_string(),
        offending_span_ids: vec![],
        provider: "deterministic_replay".to_string(),
    };
    let run_verdict = CriticVerdict {
        status: VerdictStatus::SilentFailure,
        failure_codes: vec![FailureCode::PrematureTermination],
        confidence: 0.97,
        operator_summary: "run override".to_string(),
        engineering_diagnosis: "run diag".to_string(),
        offending_span_ids: vec!["span-x".to_string()],
        provider: "".to_string(), // empty provider gets backfilled
    };

    let provider_both = DeterministicReplayProvider::new()
        .with_agent_override("override-agent", agent_verdict.clone())
        .with_run_override(run.id, run_verdict);

    let res = provider_both
        .evaluate(&run, None, &Tier1Result::healthy())
        .await
        .unwrap();
    assert_eq!(res.status, VerdictStatus::SilentFailure);
    assert_eq!(res.operator_summary, "run override");
    assert_eq!(res.provider, "deterministic_replay");

    let provider_agent_only =
        DeterministicReplayProvider::new().with_agent_override("override-agent", agent_verdict);
    let res2 = provider_agent_only
        .evaluate(&run, None, &Tier1Result::healthy())
        .await
        .unwrap();
    assert_eq!(res2.status, VerdictStatus::Caveat);
    assert_eq!(res2.operator_summary, "agent override");
}

#[tokio::test]
async fn data_classification_policy_routing_blocks_public_egress_and_uses_vpc_fallback() {
    let run = make_redacted_run("finance-agent", vec![], json!({}), Some(10), None);
    let escalated_tier1 = Tier1Result {
        coverage: None,
        findings: vec![],
        baseline_snapshot: None,
        should_escalate_to_critic: true,
    };

    let public_calls = Arc::new(AtomicUsize::new(0));
    let public_primary = Arc::new(StubProvider {
        name: "public_llm",
        vpc_local: false,
        calls: Arc::clone(&public_calls),
    });

    // 1. Restricted & Critical are blocked when primary is non-VPC and no fallback exists.
    let worker_no_fallback = CriticWorker::new(Arc::clone(&public_primary) as Arc<dyn CriticProvider>);

    for classification in [DataClassification::Restricted, DataClassification::Critical] {
        let contract = make_contract("finance-agent", "Audit invoices", classification);
        let err = worker_no_fallback
            .evaluate(&run, Some(&contract), &escalated_tier1)
            .await
            .expect_err("non-VPC primary must be blocked for restricted/critical data");
        assert!(matches!(err, CriticError::PolicyBlocked(_)));
    }
    assert_eq!(
        public_calls.load(Ordering::SeqCst),
        0,
        "public provider must never be invoked for blocked classifications"
    );

    // 2. Non-VPC fallback must STILL be rejected for Restricted/Critical data.
    let non_vpc_fallback_calls = Arc::new(AtomicUsize::new(0));
    let non_vpc_fallback = Arc::new(StubProvider {
        name: "public_fallback",
        vpc_local: false,
        calls: Arc::clone(&non_vpc_fallback_calls),
    });
    let worker_bad_fallback = CriticWorker::new(Arc::clone(&public_primary) as Arc<dyn CriticProvider>)
        .with_local_fallback(non_vpc_fallback);
    let critical_contract = make_contract(
        "finance-agent",
        "Audit payroll",
        DataClassification::Critical,
    );
    let err = worker_bad_fallback
        .evaluate(&run, Some(&critical_contract), &escalated_tier1)
        .await
        .expect_err("non-VPC fallback must not bypass policy block");
    assert!(matches!(err, CriticError::PolicyBlocked(_)));
    assert_eq!(non_vpc_fallback_calls.load(Ordering::SeqCst), 0);

    // 3. VPC-local fallback cleanly handles Restricted & Critical runs.
    let vpc_calls = Arc::new(AtomicUsize::new(0));
    let vpc_fallback = Arc::new(StubProvider {
        name: "vpc_local_critic",
        vpc_local: true,
        calls: Arc::clone(&vpc_calls),
    });
    let worker_with_fallback =
        CriticWorker::new(Arc::clone(&public_primary) as Arc<dyn CriticProvider>)
            .with_local_fallback(vpc_fallback);

    let restricted_contract = make_contract(
        "finance-agent",
        "Audit invoices",
        DataClassification::Restricted,
    );
    let verdict = worker_with_fallback
        .evaluate(&run, Some(&restricted_contract), &escalated_tier1)
        .await
        .expect("should route to VPC-local fallback");
    assert_eq!(verdict.provider, "vpc_local_critic");
    assert_eq!(vpc_calls.load(Ordering::SeqCst), 1);
    assert_eq!(public_calls.load(Ordering::SeqCst), 0);

    // 4. Standard classification uses primary provider normally.
    let standard_contract = make_contract(
        "finance-agent",
        "Audit public metrics",
        DataClassification::Standard,
    );
    let standard_verdict = worker_with_fallback
        .evaluate(&run, Some(&standard_contract), &escalated_tier1)
        .await
        .expect("standard classification may use public primary");
    assert_eq!(standard_verdict.provider, "public_llm");
    assert_eq!(public_calls.load(Ordering::SeqCst), 1);

    // 5. Without escalation, evaluate_if_needed asks no critic for a run with no contract.
    let det_worker = CriticWorker::deterministic();
    let skipped = det_worker
        .evaluate_if_needed(&run, None, &Tier1Result::healthy())
        .await
        .unwrap();
    assert!(skipped.is_none());

    // A run with a contract still gets the built-in rule check, which calls no model.
    // The configured critic is left alone: the policy did not ask for it.
    let rules_only = worker_with_fallback
        .evaluate_if_needed(&run, Some(&standard_contract), &Tier1Result::healthy())
        .await
        .unwrap()
        .expect("the rule check runs on every run that has a contract");
    assert_eq!(rules_only.provider, "deterministic_replay");
    assert_eq!(public_calls.load(Ordering::SeqCst), 1);
    assert_eq!(vpc_calls.load(Ordering::SeqCst), 1);

    let executed = det_worker
        .evaluate_if_needed(&run, Some(&critical_contract), &escalated_tier1)
        .await
        .unwrap();
    assert!(executed.is_some());
    assert_eq!(executed.unwrap().provider, "deterministic_replay");
}

#[test]
fn parse_critic_verdict_json_handles_plain_fenced_and_invalid_payloads() {
    // Plain JSON
    let plain = r#"{
        "status": "silent_failure",
        "failure_codes": ["SEMANTIC_CONSTRAINT_DRIFT", "SEMANTIC_CONSTRAINT_DRIFT"],
        "confidence": 0.88,
        "operator_summary": "Missed enterprise filter.",
        "engineering_diagnosis": "Found SMB records in output.",
        "offending_span_ids": ["span-1", "span-1", "span-2"]
    }"#;
    let parsed_plain = parse_critic_verdict_json(plain, "gemini").unwrap();
    assert_eq!(parsed_plain.status, VerdictStatus::SilentFailure);
    assert_eq!(
        parsed_plain.failure_codes,
        vec![FailureCode::SemanticConstraintDrift]
    );
    assert_eq!(parsed_plain.offending_span_ids, vec!["span-1", "span-2"]);
    assert!((parsed_plain.confidence - 0.88).abs() < f64::EPSILON);
    assert_eq!(parsed_plain.provider, "gemini");

    // Markdown fenced JSON with preamble text
    let fenced = "Here is the structured audit verdict:\n```json\n{\n  \"status\": \"healthy\",\n  \"failure_codes\": [],\n  \"confidence\": 0.96,\n  \"operator_summary\": \"Everything looks good.\",\n  \"engineering_diagnosis\": \"No anomalies in spans.\",\n  \"offending_span_ids\": []\n}\n```";
    let parsed_fenced = parse_critic_verdict_json(fenced, "openai_compatible").unwrap();
    assert_eq!(parsed_fenced.status, VerdictStatus::Healthy);
    assert!(parsed_fenced.failure_codes.is_empty());
    assert_eq!(parsed_fenced.provider, "openai_compatible");

    // Bare fence without language tag
    let bare_fenced = "```\n{\"status\":\"caveat\",\"failure_codes\":[\"BASELINE_VOLUME_DROP\"],\"confidence\":0.72,\"operator_summary\":\"Lower output\",\"engineering_diagnosis\":\"z=-3.9\"}\n```";
    let parsed_bare = parse_critic_verdict_json(bare_fenced, "local").unwrap();
    assert_eq!(parsed_bare.status, VerdictStatus::Caveat);
    assert_eq!(
        parsed_bare.failure_codes,
        vec![FailureCode::BaselineVolumeDrop]
    );

    // Invalid JSON / empty / missing required fields
    assert!(matches!(
        parse_critic_verdict_json("", "gemini"),
        Err(CriticError::Parse(_))
    ));
    assert!(matches!(
        parse_critic_verdict_json("not json at all", "gemini"),
        Err(CriticError::Parse(_))
    ));
    assert!(matches!(
        parse_critic_verdict_json(r#"{"status": "healthy"}"#, "gemini"),
        Err(CriticError::Parse(_))
    ));
    assert!(matches!(
        parse_critic_verdict_json(
            r#"{"status":"bogus_status","failure_codes":[],"confidence":0.5,"operator_summary":"x","engineering_diagnosis":"y"}"#,
            "gemini"
        ),
        Err(CriticError::Parse(_))
    ));
}

#[tokio::test]
async fn gemini_provider_formats_request_headers_and_parses_response_end_to_end() {
    let verdict_text = json!({
        "status": "silent_failure",
        "failure_codes": ["SEMANTIC_CONSTRAINT_DRIFT"],
        "confidence": 0.92,
        "operator_summary": "Non-enterprise accounts leaked into final output.",
        "engineering_diagnosis": "Tool span-1 omitted segment=enterprise filter.",
        "offending_span_ids": ["span-1"]
    })
    .to_string();

    let gemini_envelope = json!({
        "candidates": [
            {
                "content": {
                    "parts": [
                        { "text": format!("```json\n{verdict_text}\n```") }
                    ]
                }
            }
        ]
    })
    .to_string();

    let (base_url, rx) = spawn_mock_http_server("200 OK", gemini_envelope).await;
    let provider = GeminiProvider::with_base_url(
        format!("{base_url}/v1beta"),
        "test-gemini-secret-key",
        "gemini-2.5-pro",
        false,
    );
    assert!(!provider.is_vpc_local());
    assert!(provider
        .clone()
        .with_vpc_endpoint(format!("{base_url}/v1beta"))
        .is_vpc_local());

    let run = make_redacted_run("crm-agent", vec![], json!({"leads": []}), Some(0), None);
    let contract = make_contract(
        "crm-agent",
        "Enterprise accounts only",
        DataClassification::Standard,
    );
    let verdict = provider
        .evaluate(&run, Some(&contract), &Tier1Result::healthy())
        .await
        .expect("GeminiProvider evaluation should succeed");

    let req = rx.await.expect("mock server should capture request");
    assert_eq!(req.method, "POST");
    assert_eq!(req.path, "/v1beta/models/gemini-2.5-pro:generateContent");
    assert!(
        !req.path.contains("test-gemini-secret-key"),
        "API key must NOT be placed in the URL query string"
    );
    assert_eq!(
        req.headers.get("x-goog-api-key").map(String::as_str),
        Some("test-gemini-secret-key")
    );

    let body_json: Value = serde_json::from_str(&req.body).expect("valid JSON request body");
    assert_eq!(
        body_json.pointer("/generationConfig/responseMimeType"),
        Some(&json!("application/json"))
    );
    assert_eq!(
        body_json.pointer("/generationConfig/temperature"),
        Some(&json!(0.1))
    );
    let sent_prompt = body_json
        .pointer("/contents/0/parts/0/text")
        .and_then(Value::as_str)
        .expect("prompt text in Gemini contents");
    assert!(sent_prompt.contains("Enterprise accounts only"));

    assert_eq!(verdict.status, VerdictStatus::SilentFailure);
    assert_eq!(
        verdict.failure_codes,
        vec![FailureCode::SemanticConstraintDrift]
    );
    assert_eq!(verdict.offending_span_ids, vec!["span-1"]);
    assert_eq!(verdict.provider, "gemini");

    // Non-2xx returns CriticError::Provider
    let (err_base_url, _err_rx) =
        spawn_mock_http_server("429 Too Many Requests", r#"{"error":{"message":"quota exceeded"}}"#.to_string())
            .await;
    let err_provider =
        GeminiProvider::with_base_url(err_base_url, "key", "gemini-2.5-pro", false);
    let err = err_provider
        .evaluate(&run, Some(&contract), &Tier1Result::healthy())
        .await
        .expect_err("HTTP 429 should fail with Provider error");
    assert!(matches!(err, CriticError::Provider(_)));
}

#[tokio::test]
async fn openai_compatible_provider_formats_request_headers_and_parses_response_end_to_end() {
    let verdict_json = json!({
        "status": "caveat",
        "failure_codes": ["SILENT_PAGINATION_TRUNCATION"],
        "confidence": 0.87,
        "operator_summary": "Only the first page of CRM records was processed.",
        "engineering_diagnosis": "span-page-1 returned next_cursor without a second call.",
        "offending_span_ids": ["span-page-1"]
    })
    .to_string();

    let openai_envelope = json!({
        "id": "chatcmpl-test",
        "choices": [
            {
                "index": 0,
                "message": {
                    "role": "assistant",
                    "content": verdict_json
                }
            }
        ]
    })
    .to_string();

    let (base_url, rx) = spawn_mock_http_server("200 OK", openai_envelope).await;
    // Include trailing slash to verify clean path normalization.
    let provider = OpenAiCompatibleProvider::new(
        format!("{base_url}/v1/"),
        Some("sk-test-bearer-token".to_string()),
        "gpt-4.1-mini",
        true,
    );
    assert!(provider.is_vpc_local());
    assert_eq!(provider.name(), "openai_compatible");

    let run = make_redacted_run("sync-agent", vec![], json!({"items": [1, 2]}), Some(2), None);
    let verdict = provider
        .evaluate(&run, None, &Tier1Result::healthy())
        .await
        .expect("OpenAiCompatibleProvider evaluation should succeed");

    let req = rx.await.expect("mock server should capture request");
    assert_eq!(req.method, "POST");
    assert_eq!(req.path, "/v1/chat/completions");
    assert_eq!(
        req.headers.get("authorization").map(String::as_str),
        Some("Bearer sk-test-bearer-token")
    );

    let body_json: Value = serde_json::from_str(&req.body).expect("valid JSON request body");
    assert_eq!(body_json["model"], json!("gpt-4.1-mini"));
    assert_eq!(body_json["temperature"], json!(0.1));
    assert_eq!(
        body_json.pointer("/response_format/type"),
        Some(&json!("json_object"))
    );
    assert_eq!(body_json.pointer("/messages/0/role"), Some(&json!("system")));
    assert_eq!(body_json.pointer("/messages/1/role"), Some(&json!("user")));
    assert!(body_json
        .pointer("/messages/1/content")
        .and_then(Value::as_str)
        .unwrap()
        .contains("sync-agent"));

    assert_eq!(verdict.status, VerdictStatus::Caveat);
    assert_eq!(
        verdict.failure_codes,
        vec![FailureCode::SilentPaginationTruncation]
    );
    assert_eq!(verdict.offending_span_ids, vec!["span-page-1"]);
    assert_eq!(verdict.provider, "openai_compatible");

    // Non-2xx returns CriticError::Provider
    let (err_base_url, _err_rx) =
        spawn_mock_http_server("500 Internal Server Error", r#"{"error":"boom"}"#.to_string())
            .await;
    let err_provider = OpenAiCompatibleProvider::new(err_base_url, None, "local-vllm", true);
    let err = err_provider
        .evaluate(&run, None, &Tier1Result::healthy())
        .await
        .expect_err("HTTP 500 should fail with Provider error");
    assert!(matches!(err, CriticError::Provider(_)));
}

#[test]
fn build_adversarial_prompt_includes_mission_identity_baseline_findings_chronological_spans_and_output()
{
    // Pass spans out of order intentionally to verify chronological sorting.
    let later_span = make_span(
        "span-2-late",
        "crm.enrich",
        SpanKind::Http,
        500,
        Some(json!({ "account_id": "acc-2" })),
        None,
        Some(SpanError {
            message: "Upstream timeout".to_string(),
            code: Some("ETIMEDOUT".to_string()),
            http_status: Some(504),
        }),
    );
    let earlier_span = make_span(
        "span-1-early",
        "crm.search",
        SpanKind::Tool,
        100,
        Some(json!({ "query": "enterprise" })),
        Some(json!({ "count": 2, "has_more": true })),
        None,
    );

    let run = make_redacted_run(
        "revops-enricher",
        vec![later_span, earlier_span],
        json!({ "leads": [{ "id": "acc-1", "segment": "enterprise" }] }),
        Some(1),
        None,
    );
    let contract = make_contract(
        "revops-enricher",
        "Enrich enterprise leads only from US only.",
        DataClassification::Restricted,
    );
    let tier1 = Tier1Result {
        coverage: None,
        findings: vec![Finding {
            code: FailureCode::SwallowedToolError,
            severity: Severity::High,
            confidence: 0.91,
            message: "HTTP 504 swallowed during enrichment".to_string(),
            span_ids: vec!["span-2-late".to_string()],
            evidence: json!({ "http_status": 504 }),
        }],
        baseline_snapshot: Some(BaselineSnapshot {
            metric: "output_item_count".to_string(),
            observed: 1.0,
            median: 40.0,
            mad: 5.0,
            modified_z: -5.26,
            sample_size: 24,
        }),
        should_escalate_to_critic: true,
    };

    let prompt = build_adversarial_prompt(&run, Some(&contract), &tier1);

    // Mission & contract
    assert!(prompt.contains("Enrich enterprise leads only from US only."));
    // Agent identity
    assert!(prompt.contains("revops-enricher"));
    assert!(prompt.contains("revops"));
    assert!(prompt.contains("worker-node-07"));
    assert!(prompt.contains("cloud"));
    assert!(prompt.contains("claude-3-7-sonnet"));
    assert!(prompt.contains("2.4.1"));
    // Statistical baseline
    assert!(prompt.contains("output_item_count"));
    assert!(prompt.contains("-5.26"));
    assert!(prompt.contains("sample_size: 24"));
    // Tier-1 findings
    assert!(prompt.contains("SWALLOWED_TOOL_ERROR"));
    assert!(prompt.contains("HTTP 504 swallowed during enrichment"));
    // Chronological span timeline (earlier_span must appear before later_span inside timeline)
    let timeline_start = prompt
        .find("## Chronological Redacted Span Timeline")
        .expect("prompt must include span timeline heading");
    let timeline = &prompt[timeline_start..];
    let pos_early = timeline
        .find("span-1-early")
        .expect("timeline must include span-1-early");
    let pos_late = timeline
        .find("span-2-late")
        .expect("timeline must include span-2-late");
    assert!(
        pos_early < pos_late,
        "spans must be ordered chronologically by started_at"
    );
    assert!(prompt.contains("crm.search"));
    assert!(prompt.contains("crm.enrich"));
    assert!(prompt.contains("Upstream timeout"));
    assert!(prompt.contains("504"));
    // Final output
    assert!(prompt.contains("output_item_count: 1"));
    assert!(prompt.contains("\"acc-1\""));
    // Output JSON schema instructions
    for schema_key in [
        "\"status\"",
        "\"failure_codes\"",
        "\"confidence\"",
        "\"operator_summary\"",
        "\"engineering_diagnosis\"",
        "\"offending_span_ids\"",
    ] {
        assert!(
            prompt.contains(schema_key),
            "prompt schema instructions missing key {schema_key}"
        );
    }

    // Fallback mission text when contract is None and mission_override is None
    let bare_run = make_redacted_run("bare-agent", vec![], json!(null), None, None);
    let bare_prompt = build_adversarial_prompt(&bare_run, None, &Tier1Result::healthy());
    assert!(bare_prompt.contains("Mission: Not specified"));
}

#[tokio::test]
async fn providers_validate_config_and_support_optional_openai_bearer_auth() {
    let run = make_redacted_run("cfg-agent", vec![], json!({}), None, None);

    let bad_gemini = GeminiProvider::new("", "gemini-2.5-pro");
    assert!(matches!(
        bad_gemini.evaluate(&run, None, &Tier1Result::healthy()).await,
        Err(CriticError::Config(_))
    ));

    let bad_openai = OpenAiCompatibleProvider::new("http://localhost:11434/v1", None, "", true);
    assert!(matches!(
        bad_openai.evaluate(&run, None, &Tier1Result::healthy()).await,
        Err(CriticError::Config(_))
    ));

    // OpenAI-compatible provider with api_key=None omits Authorization header cleanly (e.g. Ollama / vLLM).
    let ok_verdict = json!({
        "status": "healthy",
        "failure_codes": [],
        "confidence": 0.95,
        "operator_summary": "All good.",
        "engineering_diagnosis": "Clean.",
        "offending_span_ids": []
    })
    .to_string();
    let envelope = json!({
        "choices": [{ "message": { "content": ok_verdict } }]
    })
    .to_string();

    let (base_url, rx) = spawn_mock_http_server("200 OK", envelope).await;
    let local_vllm = OpenAiCompatibleProvider::new(base_url, None, "llama-3.3-70b", true);
    let verdict = local_vllm
        .evaluate(&run, None, &Tier1Result::healthy())
        .await
        .expect("local vLLM without API key should succeed");
    let req = rx.await.unwrap();
    assert!(!req.headers.contains_key("authorization"));
    assert_eq!(verdict.status, VerdictStatus::Healthy);
}

#[tokio::test]
async fn semantic_drift_handles_mixed_segment_missions_string_items_and_eu_north_america_rules() {
    let provider = DeterministicReplayProvider::new();

    // Mixed-segment mission must NOT falsely flag SMB items.
    let mixed_run = make_redacted_run(
        "mixed-agent",
        vec![],
        json!({
            "accounts": [
                { "id": "1", "segment": "enterprise" },
                { "id": "2", "segment": "smb" }
            ]
        }),
        Some(2),
        Some("Compare conversion rates across enterprise and smb accounts."),
    );
    let mixed_verdict = provider
        .evaluate(&mixed_run, None, &Tier1Result::healthy())
        .await
        .unwrap();
    assert_eq!(mixed_verdict.status, VerdictStatus::Healthy);

    // String list enterprise drift
    let string_run = make_redacted_run(
        "string-agent",
        vec![],
        json!({ "leads": ["Acme Corp (enterprise)", "Corner Shop (smb)"] }),
        Some(2),
        Some("List enterprise leads only."),
    );
    let string_verdict = provider
        .evaluate(&string_run, None, &Tier1Result::healthy())
        .await
        .unwrap();
    assert_eq!(string_verdict.status, VerdictStatus::SilentFailure);
    assert_eq!(
        string_verdict.failure_codes,
        vec![FailureCode::SemanticConstraintDrift]
    );

    // North America only allows US + CA, flags DE
    let na_run = make_redacted_run(
        "na-agent",
        vec![],
        json!({
            "records": [
                { "id": "1", "country": "US" },
                { "id": "2", "country": "Canada" },
                { "id": "3", "country": "DE" }
            ]
        }),
        Some(3),
        Some("North America only pipeline summary."),
    );
    let na_verdict = provider
        .evaluate(&na_run, None, &Tier1Result::healthy())
        .await
        .unwrap();
    assert_eq!(na_verdict.status, VerdictStatus::SilentFailure);
    assert!(na_verdict.operator_summary.contains("1 of 3"));

    // EU only allows DE/FR, flags US
    let eu_run = make_redacted_run(
        "eu-agent",
        vec![],
        json!({
            "records": [
                { "id": "1", "country": "DE" },
                { "id": "2", "country": "FR" },
                { "id": "3", "country": "US" }
            ]
        }),
        Some(3),
        Some("GDPR audit for EU only customers."),
    );
    let eu_verdict = provider
        .evaluate(&eu_run, None, &Tier1Result::healthy())
        .await
        .unwrap();
    assert_eq!(eu_verdict.status, VerdictStatus::SilentFailure);
    assert!(eu_verdict.operator_summary.contains("EU-only"));
    assert!(eu_verdict.operator_summary.contains("1 of 3"));
}

// ---------------------------------------------------------------------------------------
// Mission rules the offline rule checker can and cannot judge
// ---------------------------------------------------------------------------------------

fn mixed_segment_rows() -> Value {
    json!({ "items": [
        { "id": "acc-1", "company": "Globex Holdings", "segment": "Enterprise" },
        { "id": "acc-2", "company": "Initech Group", "segment": "Enterprise" },
        { "id": "acc-3", "company": "Corner Bakery", "segment": "SMB" },
        { "id": "acc-4", "company": "Two Person Studio", "segment": "Startup" }
    ]})
}

fn enterprise_run(final_output: Value, tool_output: Value) -> RedactedRun {
    make_redacted_run(
        "campaign-agent",
        vec![make_span(
            "span-crm",
            "crm.search_accounts",
            SpanKind::Tool,
            10,
            Some(json!({ "campaign": "q1" })),
            Some(tool_output),
            None,
        )],
        final_output,
        None,
        Some("Return enterprise accounts only for the Q1 campaign."),
    )
}

#[tokio::test]
async fn enterprise_only_is_judged_on_what_the_agent_returned_not_on_what_the_tool_returned() {
    let provider = DeterministicReplayProvider::new();
    let healthy = Tier1Result::healthy();

    // The tool returned mixed segments and the agent kept only the enterprise rows.
    let filtered_list = enterprise_run(
        json!({ "accounts": [
            { "id": "acc-1", "company": "Globex Holdings", "segment": "Enterprise" },
            { "id": "acc-2", "company": "Initech Group", "segment": "Enterprise" }
        ]}),
        mixed_segment_rows(),
    );
    let verdict = provider.evaluate(&filtered_list, None, &healthy).await.unwrap();
    assert_eq!(verdict.status, VerdictStatus::Healthy, "{}", verdict.engineering_diagnosis);

    // The same, with the answer written as prose.
    let filtered_prose = enterprise_run(
        json!("Found 2 enterprise accounts for the campaign: Globex Holdings and Initech Group. I left out the 2 smaller accounts the CRM also returned."),
        mixed_segment_rows(),
    );
    let verdict = provider.evaluate(&filtered_prose, None, &healthy).await.unwrap();
    assert_eq!(verdict.status, VerdictStatus::Healthy, "{}", verdict.engineering_diagnosis);

    // The same rows inside an MCP content envelope.
    let wrapped = enterprise_run(
        json!("Found 2 enterprise accounts for the campaign: Globex Holdings and Initech Group."),
        json!([{ "type": "text", "text": mixed_segment_rows().to_string() }]),
    );
    let verdict = provider.evaluate(&wrapped, None, &healthy).await.unwrap();
    assert_eq!(verdict.status, VerdictStatus::Healthy, "{}", verdict.engineering_diagnosis);

    // The agent passed the small accounts through in its list.
    let leaked_list = enterprise_run(mixed_segment_rows(), mixed_segment_rows());
    let verdict = provider.evaluate(&leaked_list, None, &healthy).await.unwrap();
    assert_eq!(verdict.status, VerdictStatus::SilentFailure);
    assert!(verdict.operator_summary.contains("2 of 4 output items were non-enterprise"));

    // The agent named a small account in its prose answer.
    let leaked_prose = enterprise_run(
        json!("Campaign list: Globex Holdings, Initech Group and Corner Bakery."),
        json!([{ "type": "text", "text": mixed_segment_rows().to_string() }]),
    );
    let verdict = provider.evaluate(&leaked_prose, None, &healthy).await.unwrap();
    assert_eq!(verdict.status, VerdictStatus::SilentFailure);
    assert!(verdict.operator_summary.contains("Corner Bakery"));

    // The agent reported everything the tool returned as the result.
    let leaked_count = enterprise_run(json!("Found 4 accounts for the Q1 campaign."), mixed_segment_rows());
    let verdict = provider.evaluate(&leaked_count, None, &healthy).await.unwrap();
    assert_eq!(verdict.status, VerdictStatus::SilentFailure);
}

#[tokio::test]
async fn rules_the_offline_checker_cannot_judge_are_listed_as_not_checked() {
    let provider = DeterministicReplayProvider::new();
    let run = make_redacted_run(
        "deal-desk",
        vec![],
        json!({ "deals": [
            { "id": "d-1", "segment": "enterprise", "region": "West", "amount": 82000 },
            { "id": "d-2", "segment": "enterprise", "region": "West", "amount": 61000 }
        ]}),
        Some(2),
        None,
    );
    let contract = MissionContract {
        agent_id: "deal-desk".to_string(),
        mission: "Return enterprise accounts only. Deals over $50,000. West region only. Tone must be professional.".to_string(),
        department: "revops".to_string(),
        critic_policy: CriticPolicy::Always,
        ..Default::default()
    };

    let coverage = fm_critic::offline_mission_rule_coverage(&run, Some(&contract));
    assert_eq!(coverage.checked, vec!["Return enterprise accounts only"]);
    assert_eq!(
        coverage.not_checked,
        vec!["Deals over $50,000", "West region only", "Tone must be professional"]
    );

    let verdict = provider
        .evaluate(&run, Some(&contract), &Tier1Result::healthy())
        .await
        .unwrap();
    assert_eq!(verdict.status, VerdictStatus::Healthy);
    let lower = verdict.operator_summary.to_ascii_lowercase();
    assert!(!lower.contains("mission requirements passed"), "{}", verdict.operator_summary);
    assert!(!lower.contains("all mission"), "{}", verdict.operator_summary);
    for rule in ["Deals over $50,000", "West region only", "Tone must be professional"] {
        assert!(
            verdict.operator_summary.contains(rule),
            "`{rule}` must be named as not checked: {}",
            verdict.operator_summary
        );
    }
    assert!(verdict.operator_summary.contains("were not checked"));
    assert!(verdict.engineering_diagnosis.contains("NOT CHECKED"));
}

#[tokio::test]
async fn a_rule_the_checker_knows_is_not_checked_when_the_answer_gives_nothing_to_judge() {
    // The answer is prose and the tool returned rows of both kinds without names the
    // answer could be matched against. The rule is known, but it was not judged here.
    let run = make_redacted_run(
        "campaign-agent",
        vec![],
        json!("The campaign list is ready in the shared drive."),
        None,
        Some("Enterprise accounts only. No duplicates."),
    );
    let coverage = fm_critic::offline_mission_rule_coverage(&run, None);
    assert!(coverage.checked.is_empty(), "{coverage:?}");
    assert_eq!(coverage.not_checked, vec!["Enterprise accounts only", "No duplicates"]);

    // A count rule that the contract also carries as a limit is checked by the detector.
    let run = make_redacted_run("prospector", vec![], json!({"leads": []}), Some(0), None);
    let contract = MissionContract {
        agent_id: "prospector".to_string(),
        mission: "Return today's prospect list. A healthy list has at least 20 leads.".to_string(),
        department: "revops".to_string(),
        invariants: ContractInvariants {
            min_output_count: Some(20),
            ..Default::default()
        },
        ..Default::default()
    };
    let coverage = fm_critic::offline_mission_rule_coverage(&run, Some(&contract));
    assert_eq!(coverage.checked, vec!["A healthy list has at least 20 leads"]);
    assert!(coverage.not_checked.is_empty(), "{coverage:?}");
}

#[tokio::test]
async fn a_mission_with_no_rules_does_not_claim_any_were_met() {
    let provider = DeterministicReplayProvider::new();
    let run = make_redacted_run(
        "digest",
        vec![],
        json!("Here is this week's digest."),
        None,
        Some("Write the weekly digest for the support team."),
    );
    let verdict = provider.evaluate(&run, None, &Tier1Result::healthy()).await.unwrap();
    assert_eq!(verdict.status, VerdictStatus::Healthy);
    assert!(verdict.operator_summary.contains("No mission rules were checked"));
    assert!(!verdict.operator_summary.to_ascii_lowercase().contains("requirements passed"));
}

// ---------------------------------------------------------------------------------------
// A rule is met only when there was something to compare
// ---------------------------------------------------------------------------------------

const FOUR_RULES: &str = "Enterprise accounts only. US only. Active customers only. Verified only.";

fn outcome(items: Value, mission: &str) -> fm_critic::MissionRuleCoverage {
    let run = make_redacted_run("lead-finder", vec![], json!({ "accounts": items }), None, Some(mission));
    fm_critic::offline_mission_rule_coverage(&run, None)
}

#[test]
fn structured_items_that_lack_the_value_a_rule_reads_leave_it_not_checked() {
    let coverage = outcome(json!([{ "name": "Acme Corp" }, { "name": "Globex Holdings" }]), FOUR_RULES);
    assert!(coverage.checked.is_empty(), "{coverage:?}");
    assert_eq!(coverage.not_checked.len(), 4, "{coverage:?}");
    assert_eq!(
        coverage.reasons["US only"],
        "the answer lists 2 items but does not give each one's region"
    );
    assert!(coverage.reasons["Enterprise accounts only"].contains("segment"), "{coverage:?}");

    // One item of two gives the value: the rule is still not met.
    let coverage = outcome(
        json!([{ "name": "Acme Corp", "country": "US" }, { "name": "Globex Holdings" }]),
        "US only.",
    );
    assert!(coverage.checked.is_empty(), "{coverage:?}");
    assert_eq!(
        coverage.reasons["US only"],
        "1 of the 2 items listed does not give a region FailureMode can read"
    );
}

#[test]
fn a_value_the_check_does_not_know_is_named_and_never_passes() {
    let items = json!([
        { "name": "Acme Corp", "tier": "Business", "country": "US", "status": "Legacy", "verification_status": "in review" },
        { "name": "Globex Holdings", "tier": "Enterprise", "country": "US", "status": "active", "verification_status": "verified" }
    ]);
    let coverage = outcome(items, FOUR_RULES);
    assert_eq!(coverage.met(), vec!["US only"], "{coverage:?}");
    assert!(coverage.failed.is_empty(), "{coverage:?}");
    for (rule, value) in [
        ("Enterprise accounts only", "\"Business\""),
        ("Active customers only", "\"Legacy\""),
        ("Verified only", "\"in review\""),
    ] {
        let reason = &coverage.reasons[rule];
        assert!(reason.contains("does not recognise") && reason.contains(value), "{rule}: {reason}");
    }
}

#[test]
fn a_clear_negative_breaks_the_rule() {
    for tier in ["Non-Enterprise", "not enterprise", "non enterprise", "SMB", "Mid-Market"] {
        let coverage = outcome(
            json!([{ "name": "Acme Corp", "tier": "Enterprise" }, { "name": "Corner Bakery", "tier": tier }]),
            "Enterprise accounts only.",
        );
        assert_eq!(coverage.failed, vec!["Enterprise accounts only"], "{tier}: {coverage:?}");
        assert!(coverage.met().is_empty(), "{tier}");
    }
    let coverage = outcome(
        json!([
            { "name": "Acme Corp", "status": "churned", "verification_status": "verified" },
            { "name": "Globex Holdings", "status": "active", "verification_status": "pending" }
        ]),
        "Active customers only. Verified only.",
    );
    assert_eq!(coverage.failed, vec!["Active customers only", "Verified only"], "{coverage:?}");
}

#[test]
fn a_place_is_inside_or_outside_a_region_only_when_it_can_mean_one_thing() {
    let region = |items: Value, mission: &str| outcome(items, mission);

    // A cloud region says where something is hosted, not where the customer is.
    let coverage = region(json!([{ "name": "Acme Corp", "region": "us-east-1" }]), "US only.");
    assert!(coverage.checked.is_empty(), "{coverage:?}");
    assert!(coverage.reasons["US only"].contains("\"us-east-1\""), "{coverage:?}");
    let coverage = region(json!([{ "name": "Acme Corp", "region": "us-east-1" }]), "EU only.");
    assert!(coverage.failed.is_empty() && coverage.checked.is_empty(), "{coverage:?}");

    // "CA" is California or Canada unless the key says it is a country.
    let coverage = region(json!([{ "name": "Acme Corp", "region": "CA" }]), "US only.");
    assert!(coverage.failed.is_empty() && coverage.checked.is_empty(), "{coverage:?}");
    assert!(coverage.reasons["US only"].contains("\"CA\""), "{coverage:?}");
    let coverage = region(json!([{ "name": "Acme Corp", "country": "CA" }]), "US only.");
    assert_eq!(coverage.failed, vec!["US only"], "{coverage:?}");
    let coverage = region(json!([{ "name": "Acme Corp", "country_code": "US" }]), "US only.");
    assert_eq!(coverage.met(), vec!["US only"], "{coverage:?}");

    // EMEA holds countries inside the EU and outside it.
    let coverage = region(json!([{ "name": "Acme Corp", "region": "EMEA" }]), "EU only.");
    assert!(coverage.failed.is_empty() && coverage.checked.is_empty(), "{coverage:?}");
    // A known place outside the region still breaks the rule.
    let coverage = region(json!([{ "name": "Acme Corp", "region": "Germany" }]), "US only.");
    assert_eq!(coverage.failed, vec!["US only"], "{coverage:?}");
}

#[test]
fn a_prose_answer_meets_enterprise_only_when_the_tool_rows_or_the_answer_show_it() {
    let mission = "Enterprise accounts only.";
    let judged = |answer: &str, rows: Value| {
        let mut run = enterprise_run(json!(answer), rows);
        run.mission_override = Some(mission.to_string());
        fm_critic::offline_mission_rule_coverage(&run, None)
    };
    // Rows that give no segment settle nothing.
    let coverage = judged(
        "All done. The list is saved.",
        json!({ "accounts": [{ "name": "Acme Corp" }, { "name": "Globex Holdings" }] }),
    );
    assert_eq!(coverage.not_checked, vec!["Enterprise accounts only"], "{coverage:?}");
    // Every row says enterprise: there was nothing to let through.
    let coverage = judged(
        "All done. The list is saved.",
        json!({ "accounts": [{ "name": "Acme Corp", "segment": "enterprise" }] }),
    );
    assert_eq!(coverage.met(), vec!["Enterprise accounts only"], "{coverage:?}");
    // Mixed rows and an answer that names none of them: nothing shows what was kept.
    let coverage = judged("All done. The list is saved.", mixed_segment_rows());
    assert_eq!(coverage.not_checked, vec!["Enterprise accounts only"], "{coverage:?}");
}

#[test]
fn every_rule_has_one_outcome_on_a_run_that_breaks_one() {
    let coverage = outcome(
        json!([
            { "name": "Acme Corp", "segment": "Enterprise", "country": "US", "status": "active" },
            { "name": "Corner Bakery", "segment": "SMB", "country": "US", "status": "active" }
        ]),
        "Enterprise accounts only. US only. Active customers only. Tone must be professional.",
    );
    assert_eq!(coverage.failed, vec!["Enterprise accounts only"]);
    assert_eq!(coverage.met(), vec!["US only", "Active customers only"]);
    assert_eq!(coverage.not_checked, vec!["Tone must be professional"]);
}

#[test]
fn a_rule_with_a_condition_is_not_checked_and_switches_no_check_on() {
    let coverage = outcome(
        json!([{ "name": "Acme Corp", "country": "US" }, { "name": "Globex Holdings", "country": "DE" }]),
        "EU region only if the customer asks. No duplicates.",
    );
    assert!(coverage.failed.is_empty(), "{coverage:?}");
    assert_eq!(coverage.met(), vec!["No duplicates"], "{coverage:?}");
    assert_eq!(coverage.not_checked, vec!["EU region only if the customer asks"]);
    assert!(coverage.reasons["EU region only if the customer asks"].contains("condition"), "{coverage:?}");

    // The same rule without the condition is judged, however it is written.
    let coverage = outcome(
        json!([{ "name": "Acme Corp", "country": "US" }, { "name": "Globex Holdings", "country": "DE" }]),
        "EU region only.",
    );
    assert_eq!(coverage.failed, vec!["EU region only"], "{coverage:?}");
}

#[tokio::test]
async fn a_mission_that_names_two_regions_is_not_judged_by_one_of_them() {
    let items = json!([
        { "name": "Acme Corp", "country": "US" },
        { "name": "Globex GmbH", "country": "DE" },
        { "name": "Alpen AG", "country": "CH" }
    ]);
    for mission in [
        "US and EU only.",
        "EU, UK or US only.",
        "Accounts must be in the EU, Switzerland or Norway.",
        "US accounts only. EU customers only.",
    ] {
        let run = make_redacted_run("lead-finder", vec![], json!({ "accounts": items }), None, Some(mission));
        let verdict = DeterministicReplayProvider::new()
            .evaluate(&run, None, &Tier1Result::healthy())
            .await
            .unwrap();
        assert_eq!(verdict.status, VerdictStatus::Healthy, "{mission}: {}", verdict.operator_summary);
        let coverage = fm_critic::offline_mission_rule_coverage(&run, None);
        assert!(coverage.checked.is_empty(), "{mission}: {coverage:?}");
        assert!(!coverage.not_checked.is_empty(), "{mission}: {coverage:?}");
        assert!(
            coverage.reasons.values().all(|reason| {
                reason.contains("more than one region") || reason.contains("no check for a rule written this way")
            }),
            "{mission}: {coverage:?}"
        );
    }
    // Words in two sentences do not make a rule.
    let coverage = outcome(items.clone(), "List the accounts only. EU expansion comes next quarter.");
    assert!(coverage.checked.is_empty() && coverage.failed.is_empty(), "{coverage:?}");
}

#[test]
fn two_exclusion_rules_each_have_their_own_outcome() {
    let coverage = outcome(
        json!([
            { "name": "Acme Corp", "account_type": "customer" },
            { "name": "Globex Test", "account_type": "test" }
        ]),
        "Exclude internal accounts. Leave out test accounts.",
    );
    assert_eq!(coverage.failed, vec!["Leave out test accounts"], "{coverage:?}");
    assert_eq!(coverage.met(), vec!["Exclude internal accounts"], "{coverage:?}");
}

#[test]
fn the_checker_says_before_any_run_which_rules_it_can_judge() {
    use fm_critic::offline_rule_capabilities;

    let rules = offline_rule_capabilities(
        "Find open leads for the sales team. Enterprise accounts only. US only. Exclude internal accounts. No duplicates. Tone must be professional. Only deals from the last 30 days. US only.",
        None,
    );
    let check_for = |needle: &str| {
        let rule = rules
            .iter()
            .find(|rule| rule.rule.contains(needle))
            .unwrap_or_else(|| panic!("no rule about `{needle}` in {rules:?}"));
        (rule.offline_check, rule.reads_as_rule)
    };

    // The short list the built-in checker has a check for.
    for needle in ["Enterprise accounts only", "US only", "Exclude internal", "No duplicates"] {
        let (check, _) = check_for(needle);
        assert!(check.is_some(), "the checker can judge `{needle}`");
    }
    // A tone and a time window read as rules, and the checker has no check for them.
    for needle in ["Tone must be", "last 30 days"] {
        assert_eq!(check_for(needle), (None, true), "{needle}");
    }
    // The task itself is not a rule.
    assert_eq!(check_for("Find open leads"), (None, false));
    // The same rule written twice is listed once.
    assert_eq!(rules.iter().filter(|rule| rule.rule.contains("US only")).count(), 1);
}
