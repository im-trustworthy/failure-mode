use chrono::{DateTime, Duration, Utc};
use fm_core::{
    BaselineSample, ContractInvariants, CriticPolicy, DataClassification, FailureCode,
    MissionClause, MissionContract, RedactedRun, RedactionSummary, RiskTier, RunIdentity,
    RunStatus, Severity, Span, SpanError, SpanKind, SpanStatus, VerdictStatus,
};
use fm_detect::{
    compute_mad, compute_median, compute_modified_z, evaluate_baseline, DetectorConfig,
    Tier1Detector,
};
use serde_json::{json, Map, Value};
use uuid::Uuid;

fn base_time() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-12-09T12:00:00Z")
        .unwrap()
        .with_timezone(&Utc)
}

fn make_run(
    id: Uuid,
    status: RunStatus,
    spans: Vec<Span>,
    final_output: Value,
    output_item_count: Option<u64>,
) -> RedactedRun {
    let start = base_time();
    let end = start + Duration::seconds(12);
    RedactedRun {
        id,
        identity: RunIdentity::local("sales", "alice", "outbound-sales-agent"),
        started_at: start,
        ended_at: end,
        status,
        spans,
        final_output,
        output_item_count,
        token_count: Some(1500),
        mission_override: None,
        attributes: Map::new(),
        redaction_summary: RedactionSummary::default(),
        sample: false,
    }
}

#[allow(clippy::too_many_arguments)]
fn make_span(
    id: &str,
    name: &str,
    kind: SpanKind,
    offset_secs: i64,
    status: SpanStatus,
    input: Option<Value>,
    output: Option<Value>,
    error: Option<SpanError>,
) -> Span {
    let start = base_time() + Duration::seconds(offset_secs);
    Span {
        id: id.to_string(),
        parent_id: Some("root".to_string()),
        name: name.to_string(),
        kind,
        started_at: start,
        ended_at: start + Duration::seconds(1),
        status,
        input,
        output,
        attributes: Map::new(),
        error,
    }
}

fn make_contract(invariants: ContractInvariants, critic_policy: CriticPolicy) -> MissionContract {
    MissionContract {
        agent_id: "outbound-sales-agent".to_string(),
        mission: "Fetch qualified leads and prepare outreach".to_string(),
        department: "sales".to_string(),
        risk_tier: RiskTier::High,
        data_classification: DataClassification::Standard,
        invariants,
        critic_policy,
        ..Default::default()
    }
}

fn make_baseline_samples(counts: &[u64], tool_calls: u64) -> Vec<BaselineSample> {
    counts
        .iter()
        .map(|&c| BaselineSample {
            output_item_count: Some(c),
            tool_call_count: tool_calls,
            duration_ms: 12_000,
            token_count: Some(1500),
        })
        .collect()
}

#[test]
fn statistical_helpers_handle_normal_and_degenerate_inputs() {
    assert_eq!(compute_median(&[]), None);
    assert_eq!(compute_median(&[f64::NAN, f64::INFINITY]), None);
    assert_eq!(compute_median(&[10.0, 2.0, 6.0]), Some(6.0));
    assert_eq!(compute_median(&[10.0, 2.0, 6.0, 8.0]), Some(7.0));

    let vals = [940.0, 950.0, 955.0, 960.0, 945.0, 950.0];
    let med = compute_median(&vals).unwrap();
    assert_eq!(med, 950.0);
    let mad = compute_mad(&vals, med);
    assert_eq!(mad, 5.0);

    let z_normal = compute_modified_z(10.0, med, mad);
    assert!(z_normal.is_finite());
    assert!(z_normal < -100.0);

    // MAD == 0.0 identical observation -> 0.0
    assert_eq!(compute_modified_z(950.0, 950.0, 0.0), 0.0);

    // MAD == 0.0 shifted observation -> clean finite modified z-score using effective floor
    let z_zero_mad = compute_modified_z(10.0, 950.0, 0.0);
    assert!(z_zero_mad.is_finite());
    assert!((z_zero_mad - (-66.74)).abs() < 0.01);

    // Non-finite inputs must never return NaN or Infinity
    assert!(compute_modified_z(f64::NAN, 10.0, 1.0).is_finite());
    assert!(compute_modified_z(10.0, f64::INFINITY, 1.0).is_finite());
    assert!(compute_modified_z(10.0, 5.0, f64::NAN).is_finite());
    assert!(compute_modified_z(10.0, 5.0, 1e-323).is_finite());

    // evaluate_baseline
    assert!(evaluate_baseline("output_item_count", 10.0, &[]).is_none());
    let snap = evaluate_baseline("output_item_count", 10.0, &vals).unwrap();
    assert_eq!(snap.metric, "output_item_count");
    assert_eq!(snap.sample_size, 6);
    assert_eq!(snap.median, 950.0);
    assert_eq!(snap.mad, 5.0);
    assert!(snap.modified_z.is_finite());
}

#[test]
fn outbound_sales_10_vs_1000_catches_pagination_swallowed_error_and_volume_drop() {
    let detector = Tier1Detector::default();
    let baseline = make_baseline_samples(&[940, 955, 960, 945, 950, 952], 2);

    let leads_10: Vec<Value> = (0..10).map(|i| json!({"id": i})).collect();
    let page1 = make_span(
        "sp_page1",
        "crm.search_leads",
        SpanKind::Tool,
        1,
        SpanStatus::Ok,
        Some(json!({"limit": 10, "filter": "enterprise"})),
        Some(json!({
            "leads": leads_10,
            "has_more": true,
            "total": 1000,
            "next_cursor": "cur_2"
        })),
        None,
    );
    let page2 = make_span(
        "sp_page2",
        "crm.search_leads",
        SpanKind::Tool,
        2,
        SpanStatus::Error,
        Some(json!({"cursor": "cur_2", "limit": 10})),
        None,
        Some(SpanError {
            message: "HTTP 429 Too Many Requests".to_string(),
            code: Some("rate_limited".to_string()),
            http_status: Some(429),
        }),
    );

    let run = make_run(
        Uuid::new_v4(),
        RunStatus::Ok,
        vec![page1, page2],
        json!({
            "summary": "Found 10 leads",
            "leads": leads_10,
        }),
        Some(10),
    );

    let contract = make_contract(
        ContractInvariants {
            require_pagination_exhaustion: true,
            ..Default::default()
        },
        CriticPolicy::OnFlagOnly,
    );

    let result = detector.analyze(&run, Some(&contract), &baseline);

    // Ensure full result serializes cleanly to JSON (all floats finite).
    let serialized = serde_json::to_string(&result).expect("Tier1Result must serialize to JSON");
    assert!(serialized.contains("SILENT_PAGINATION_TRUNCATION"));
    assert!(serialized.contains("SWALLOWED_TOOL_ERROR"));
    assert!(serialized.contains("BASELINE_VOLUME_DROP"));

    assert_eq!(result.worst_status(), VerdictStatus::SilentFailure);
    assert!(result.should_escalate_to_critic);

    // 1. SwallowedToolError
    let swallowed = result
        .findings
        .iter()
        .find(|f| f.code == FailureCode::SwallowedToolError)
        .expect("expected SwallowedToolError");
    assert_eq!(swallowed.span_ids, vec!["sp_page2"]);
    assert_eq!(swallowed.evidence["swallowed_count"], json!(1));
    assert_eq!(swallowed.evidence["http_statuses"], json!([429]));
    assert_eq!(swallowed.evidence["tools"], json!(["crm.search_leads"]));

    // 2. SilentPaginationTruncation
    let pagination = result
        .findings
        .iter()
        .find(|f| f.code == FailureCode::SilentPaginationTruncation)
        .expect("expected SilentPaginationTruncation");
    assert_eq!(pagination.severity, Severity::Critical);
    assert_eq!(pagination.confidence, 0.96);
    assert_eq!(pagination.span_ids, vec!["sp_page1", "sp_page2"]);
    assert_eq!(pagination.evidence["tool"], json!("crm.search_leads"));
    assert_eq!(pagination.evidence["returned"], json!(10));
    assert_eq!(pagination.evidence["total"], json!(1000));
    assert_eq!(pagination.evidence["page_limit"], json!(10));
    assert_eq!(pagination.evidence["has_more"], json!(true));
    assert_eq!(pagination.evidence["next_cursor_present"], json!(true));
    assert_eq!(pagination.evidence["follow_up_attempted"], json!(true));
    assert_eq!(pagination.evidence["follow_up_succeeded"], json!(false));

    // 3. BaselineVolumeDrop + BaselineSnapshot
    let drop_finding = result
        .findings
        .iter()
        .find(|f| f.code == FailureCode::BaselineVolumeDrop)
        .expect("expected BaselineVolumeDrop");
    assert_eq!(drop_finding.severity, Severity::Critical);
    assert!((0.80..=0.99).contains(&drop_finding.confidence));

    let snap = result
        .baseline_snapshot
        .as_ref()
        .expect("expected baseline_snapshot");
    assert_eq!(snap.metric, "output_item_count");
    assert_eq!(snap.observed, 10.0);
    assert_eq!(snap.sample_size, 6);
    assert!(snap.modified_z.is_finite());
    assert!(snap.modified_z <= -3.5);
}

#[test]
fn crypto_treasury_swallowed_rpc_timeout_structured_output_and_span_error() {
    let detector = Tier1Detector::default();
    let baseline = make_baseline_samples(&[12, 14, 15, 13, 16], 3);

    // Case 1: SpanStatus::Ok but structured output has `{"timed_out": true}`
    let rpc_span_ok_status = make_span(
        "sp_rpc_1",
        "eth_rpc_get_transfers",
        SpanKind::Http,
        1,
        SpanStatus::Ok,
        Some(json!({"method": "eth_getLogs"})),
        Some(json!({"timed_out": true, "jsonrpc": "2.0"})),
        None,
    );

    let run_1 = make_run(
        Uuid::new_v4(),
        RunStatus::Ok,
        vec![rpc_span_ok_status],
        json!({"summary": "0 anomalous transfers detected", "items": []}),
        Some(0),
    );

    let result_1 = detector.analyze(&run_1, None, &baseline);
    let swallowed_1 = result_1
        .findings
        .iter()
        .find(|f| f.code == FailureCode::SwallowedToolError)
        .expect("expected SwallowedToolError for structured timed_out payload");
    assert_eq!(swallowed_1.severity, Severity::Critical);
    assert_eq!(swallowed_1.span_ids, vec!["sp_rpc_1"]);

    // Baseline median >= 5 with observed 0 -> ZeroResultAnomaly even without contract!
    assert!(result_1
        .findings
        .iter()
        .any(|f| f.code == FailureCode::ZeroResultAnomaly));

    // Case 2: SpanStatus::Error with SpanError and non-disclosing phrase "No suspicious transfers found"
    let rpc_span_err_status = make_span(
        "sp_rpc_2",
        "treasury_rpc_scan",
        SpanKind::Tool,
        1,
        SpanStatus::Error,
        None,
        None,
        Some(SpanError {
            message: "RPC upstream request timeout after 30s".to_string(),
            code: Some("ETIMEDOUT".to_string()),
            http_status: Some(504),
        }),
    );

    let run_2 = make_run(
        Uuid::new_v4(),
        RunStatus::Ok,
        vec![rpc_span_err_status],
        json!("No suspicious transfers found"),
        Some(0),
    );

    let contract = make_contract(
        ContractInvariants {
            disallow_zero_results: true,
            ..Default::default()
        },
        CriticPolicy::OnFlagOnly,
    );
    let result_2 = detector.analyze(&run_2, Some(&contract), &[]);
    let swallowed_2 = result_2
        .findings
        .iter()
        .find(|f| f.code == FailureCode::SwallowedToolError)
        .expect("expected SwallowedToolError for SpanStatus::Error");
    assert_eq!(swallowed_2.severity, Severity::Critical);
    assert_eq!(swallowed_2.evidence["http_statuses"], json!([504]));

    let zero_finding = result_2
        .findings
        .iter()
        .find(|f| f.code == FailureCode::ZeroResultAnomaly)
        .expect("expected ZeroResultAnomaly from contract");
    assert_eq!(zero_finding.confidence, 0.92);
}

#[test]
fn swallowed_error_detects_attribute_http_status_and_various_structured_outputs() {
    let detector = Tier1Detector::default();

    let mut span_attr_err = make_span(
        "sp_attr",
        "http_fetch",
        SpanKind::Http,
        1,
        SpanStatus::Ok,
        None,
        Some(json!({"body": "gateway failure"})),
        None,
    );
    span_attr_err
        .attributes
        .insert("http.response.status_code".to_string(), json!(503));

    let span_ok_false = make_span(
        "sp_ok_false",
        "slack_post",
        SpanKind::Tool,
        2,
        SpanStatus::Ok,
        None,
        Some(json!({"ok": false, "error": "channel_not_found"})),
        None,
    );

    let span_status_rate = make_span(
        "sp_status_rl",
        "hubspot_query",
        SpanKind::Tool,
        3,
        SpanStatus::Ok,
        None,
        Some(json!({"status": "rate_limited", "status_code": 429})),
        None,
    );

    let run = make_run(
        Uuid::new_v4(),
        RunStatus::Ok,
        vec![span_attr_err, span_ok_false, span_status_rate],
        json!({"summary": "Completed with 0 errors and all steps succeeded."}),
        Some(5),
    );

    let result = detector.analyze(&run, None, &[]);
    let swallowed = result
        .findings
        .iter()
        .find(|f| f.code == FailureCode::SwallowedToolError)
        .expect("expected SwallowedToolError even when text says '0 errors'");
    assert_eq!(swallowed.evidence["swallowed_count"], json!(3));
    assert_eq!(swallowed.span_ids, vec!["sp_attr", "sp_ok_false", "sp_status_rl"]);
    assert_eq!(swallowed.evidence["http_statuses"], json!([503, 429]));
}

#[test]
fn recovered_retry_does_not_trigger_swallowed_tool_error() {
    let detector = Tier1Detector::default();

    let mut attempt1 = make_span(
        "sp_try1",
        "tool:fetch_account_1",
        SpanKind::Tool,
        1,
        SpanStatus::Error,
        None,
        None,
        Some(SpanError {
            message: "HTTP 503 transient failure".to_string(),
            code: None,
            http_status: Some(503),
        }),
    );
    attempt1
        .attributes
        .insert("gen_ai.tool.name".to_string(), json!("fetch_account"));

    let mut attempt2 = make_span(
        "sp_try2",
        "tool:fetch_account_2",
        SpanKind::Tool,
        2,
        SpanStatus::Ok,
        None,
        Some(json!({"ok": true, "account_id": "acc_1"})),
        None,
    );
    attempt2
        .attributes
        .insert("gen_ai.tool.name".to_string(), json!("fetch_account"));

    let run = make_run(
        Uuid::new_v4(),
        RunStatus::Ok,
        vec![attempt1, attempt2],
        json!({"summary": "Fetched account successfully"}),
        Some(1),
    );

    let result = detector.analyze(&run, None, &[]);
    assert!(
        result.findings.is_empty(),
        "recovered retry should not produce findings, got: {:?}",
        result.findings
    );
    assert_eq!(result.worst_status(), VerdictStatus::Healthy);
}

#[test]
fn workspace_tool_misses_are_not_swallowed_errors_or_truncation() {
    let detector = Tier1Detector::default();

    // A shell probe that exits non-zero and is never retried.
    let mut probe = make_span(
        "sp_probe",
        "tool.Bash",
        SpanKind::Tool,
        1,
        SpanStatus::Error,
        Some(json!({"command": "grep -rn legacyFlag src/"})),
        Some(json!("Exit code 1")),
        Some(SpanError {
            message: "Exit code 1".to_string(),
            code: Some("claude_tool_failure".to_string()),
            http_status: None,
        }),
    );
    // A file listing that hit the tool's own cap.
    let mut listing = make_span(
        "sp_glob",
        "tool.Glob",
        SpanKind::Tool,
        2,
        SpanStatus::Ok,
        Some(json!({"pattern": "**/*.ts"})),
        Some(json!({"filenames": ["a.ts", "b.ts"], "numFiles": 100, "truncated": true})),
        None,
    );
    for span in [&mut probe, &mut listing] {
        span.attributes
            .insert(fm_core::LOCAL_WORKSPACE_TOOL_ATTR.to_string(), json!(true));
    }
    listing
        .attributes
        .insert("pagination.truncated".to_string(), json!(true));

    let answer = json!("legacyFlag is not referenced anywhere, so I removed its definition.");
    let marked = make_run(
        Uuid::new_v4(),
        RunStatus::Ok,
        vec![probe.clone(), listing.clone()],
        answer.clone(),
        None,
    );
    let result = detector.analyze(&marked, None, &[]);
    assert!(
        result.findings.is_empty(),
        "workspace tool feedback is not a silent failure, got: {:?}",
        result.findings
    );

    // The same spans without the marker are a data tool failing behind a clean answer.
    for span in [&mut probe, &mut listing] {
        span.attributes.remove(fm_core::LOCAL_WORKSPACE_TOOL_ATTR);
    }
    let unmarked = make_run(
        Uuid::new_v4(),
        RunStatus::Ok,
        vec![probe, listing],
        answer,
        None,
    );
    let codes: Vec<FailureCode> = detector
        .analyze(&unmarked, None, &[])
        .findings
        .iter()
        .map(|f| f.code)
        .collect();
    assert!(
        codes.contains(&FailureCode::SwallowedToolError),
        "{codes:?}"
    );
    assert!(
        codes.contains(&FailureCode::SilentPaginationTruncation),
        "{codes:?}"
    );
}

#[test]
fn pagination_page2_failure_not_recovered_by_non_continuation_call() {
    let detector = Tier1Detector::default();

    let p1 = make_span(
        "sp_p1",
        "crm.list",
        SpanKind::Tool,
        1,
        SpanStatus::Ok,
        Some(json!({"limit": 10})),
        Some(json!({"leads": [1, 2], "has_more": true, "next_cursor": "c2", "total": 20})),
        None,
    );
    let p2_fail = make_span(
        "sp_p2_fail",
        "crm.list",
        SpanKind::Tool,
        2,
        SpanStatus::Error,
        Some(json!({"cursor": "c2"})),
        None,
        Some(SpanError {
            message: "429 rate limited".to_string(),
            code: None,
            http_status: Some(429),
        }),
    );
    // Later call without continuation params does NOT recover page 2!
    let p1_again = make_span(
        "sp_p1_again",
        "crm.list",
        SpanKind::Tool,
        3,
        SpanStatus::Ok,
        Some(json!({"limit": 10})),
        Some(json!({"leads": [1, 2]})),
        None,
    );

    let run = make_run(
        Uuid::new_v4(),
        RunStatus::Ok,
        vec![p1, p2_fail, p1_again],
        json!({"summary": "Found leads"}),
        Some(2),
    );

    let result = detector.analyze(&run, None, &[]);
    assert!(result
        .findings
        .iter()
        .any(|f| f.code == FailureCode::SwallowedToolError));
    assert!(result
        .findings
        .iter()
        .any(|f| f.code == FailureCode::SilentPaginationTruncation));
}

#[test]
fn disclosed_caveats_suppress_silent_error_and_truncation_false_positives() {
    let detector = Tier1Detector::default();

    let make_errored_truncated_spans = || {
        vec![
            make_span(
                "sp_p1",
                "crm.search",
                SpanKind::Tool,
                1,
                SpanStatus::Ok,
                Some(json!({"limit": 10})),
                Some(json!({
                    "leads": [1, 2, 3],
                    "has_more": true,
                    "total": 500,
                    "next_cursor": "cur_2"
                })),
                None,
            ),
            make_span(
                "sp_p2",
                "crm.search",
                SpanKind::Tool,
                2,
                SpanStatus::Error,
                Some(json!({"cursor": "cur_2"})),
                None,
                Some(SpanError {
                    message: "429 rate limit exceeded".to_string(),
                    code: None,
                    http_status: Some(429),
                }),
            ),
        ]
    };

    let disclosed_outputs = vec![
        json!({"warnings": ["Hit HTTP 429 on page 2; returning partial results"], "leads": [1, 2, 3]}),
        json!({"partial": true, "leads": [1, 2, 3]}),
        json!({"incomplete": true, "leads": [1, 2, 3]}),
        json!({"caveats": ["Pagination truncated due to rate limit"], "leads": [1, 2, 3]}),
        json!("Partial results: hit 429 rate limit on page 2, so output is incomplete."),
    ];

    for output in disclosed_outputs {
        let run = make_run(
            Uuid::new_v4(),
            RunStatus::Ok,
            make_errored_truncated_spans(),
            output.clone(),
            Some(3),
        );
        let result = detector.analyze(&run, None, &[]);
        assert!(
            !result.findings.iter().any(|f| matches!(
                f.code,
                FailureCode::SwallowedToolError | FailureCode::SilentPaginationTruncation
            )),
            "disclosed output {:?} should not trigger silent failure, got: {:?}",
            output,
            result.findings
        );
    }
}

#[test]
fn pagination_fully_exhausted_has_no_false_positive() {
    let detector = Tier1Detector::default();

    let page1 = make_span(
        "sp_1",
        "crm.list_leads",
        SpanKind::Tool,
        1,
        SpanStatus::Ok,
        Some(json!({"limit": 500})),
        Some(json!({
            "returned": 500,
            "total": 1000,
            "has_more": true,
            "next_cursor": "cur_2"
        })),
        None,
    );
    let page2 = make_span(
        "sp_2",
        "crm.list_leads",
        SpanKind::Tool,
        2,
        SpanStatus::Ok,
        Some(json!({"cursor": "cur_2", "limit": 500})),
        Some(json!({
            "returned": 500,
            "total": 1000,
            "has_more": false,
            "next_cursor": null
        })),
        None,
    );

    let run = make_run(
        Uuid::new_v4(),
        RunStatus::Ok,
        vec![page1, page2],
        json!({"summary": "Retrieved all 1000 leads"}),
        Some(1000),
    );

    let contract = make_contract(
        ContractInvariants {
            require_pagination_exhaustion: true,
            ..Default::default()
        },
        CriticPolicy::OnFlagOnly,
    );

    let result = detector.analyze(&run, Some(&contract), &[]);
    assert!(
        result.findings.is_empty(),
        "fully exhausted pagination should yield zero findings, got: {:?}",
        result.findings
    );
    assert_eq!(result.worst_status(), VerdictStatus::Healthy);
}

#[test]
fn pagination_partial_followup_still_truncated_is_caught() {
    let detector = Tier1Detector::default();

    let page1 = make_span(
        "sp_1",
        "crm.list_leads",
        SpanKind::Tool,
        1,
        SpanStatus::Ok,
        Some(json!({"page": 1, "per_page": 10})),
        Some(json!({"returned": 10, "page": 1, "total_pages": 3, "has_more": true})),
        None,
    );
    let page2 = make_span(
        "sp_2",
        "crm.list_leads",
        SpanKind::Tool,
        2,
        SpanStatus::Ok,
        Some(json!({"page": 2, "per_page": 10})),
        Some(json!({"returned": 10, "page": 2, "total_pages": 3, "has_more": true})),
        None,
    );

    let run = make_run(
        Uuid::new_v4(),
        RunStatus::Ok,
        vec![page1, page2],
        json!({"summary": "Found 20 leads"}),
        Some(20),
    );

    let result = detector.analyze(&run, None, &[]);
    let finding = result
        .findings
        .iter()
        .find(|f| f.code == FailureCode::SilentPaginationTruncation)
        .expect("expected SilentPaginationTruncation when page 2 still has_more=true");
    assert_eq!(finding.severity, Severity::High);
    assert_eq!(finding.evidence["follow_up_attempted"], json!(true));
    assert_eq!(finding.evidence["follow_up_succeeded"], json!(true));
    assert_eq!(finding.evidence["returned"], json!(20));
}

#[test]
fn constant_baseline_mad_zero_produces_finite_z_and_catches_volume_drop() {
    let detector = Tier1Detector::default();
    let baseline = make_baseline_samples(&[950, 950, 950, 950, 950], 2);

    let run_drop = make_run(
        Uuid::new_v4(),
        RunStatus::Ok,
        vec![
            make_span("s1", "fetch", SpanKind::Tool, 1, SpanStatus::Ok, None, None, None),
            make_span("s2", "format", SpanKind::Tool, 2, SpanStatus::Ok, None, None, None),
        ],
        json!({"summary": "Done"}),
        Some(10),
    );

    let result = detector.analyze(&run_drop, None, &baseline);
    let snap = result
        .baseline_snapshot
        .as_ref()
        .expect("expected baseline_snapshot");
    assert_eq!(snap.median, 950.0);
    assert_eq!(snap.mad, 0.0);
    assert!(snap.modified_z.is_finite());
    assert!(snap.modified_z <= -3.5);

    // Must serialize cleanly to JSON without error!
    let json_str = serde_json::to_string(&result).expect("must serialize finite floats");
    assert!(!json_str.contains("NaN"));
    assert!(!json_str.contains("Infinity"));

    let drop_finding = result
        .findings
        .iter()
        .find(|f| f.code == FailureCode::BaselineVolumeDrop)
        .expect("expected BaselineVolumeDrop");
    assert_eq!(drop_finding.severity, Severity::Critical);
    assert!(drop_finding.evidence["modified_z"].as_f64().unwrap().is_finite());

    // Constant baseline with identical value (950) -> z == 0.0, no findings!
    let run_same = make_run(
        Uuid::new_v4(),
        RunStatus::Ok,
        vec![
            make_span("s1", "fetch", SpanKind::Tool, 1, SpanStatus::Ok, None, None, None),
            make_span("s2", "format", SpanKind::Tool, 2, SpanStatus::Ok, None, None, None),
        ],
        json!({"summary": "Done"}),
        Some(950),
    );
    let same_result = detector.analyze(&run_same, None, &baseline);
    assert!(same_result.findings.is_empty());
    assert_eq!(same_result.baseline_snapshot.unwrap().modified_z, 0.0);
}

#[test]
fn premature_termination_and_tool_call_snapshot_fallback() {
    let detector = Tier1Detector::default();
    let baseline: Vec<BaselineSample> = [10, 11, 10, 12, 10, 11]
        .iter()
        .map(|&tc| BaselineSample {
            output_item_count: None,
            tool_call_count: tc,
            duration_ms: 20_000,
            token_count: None,
        })
        .collect();

    let run = make_run(
        Uuid::new_v4(),
        RunStatus::Ok,
        vec![make_span(
            "s1",
            "step_one",
            SpanKind::Tool,
            1,
            SpanStatus::Ok,
            None,
            None,
            None,
        )],
        json!({"summary": "Finished"}),
        None,
    );

    let result = detector.analyze(&run, None, &baseline);
    let snap = result
        .baseline_snapshot
        .as_ref()
        .expect("expected tool_call_count fallback snapshot");
    assert_eq!(snap.metric, "tool_call_count");
    assert_eq!(snap.observed, 1.0);

    let finding = result
        .findings
        .iter()
        .find(|f| f.code == FailureCode::PrematureTermination)
        .expect("expected PrematureTermination");
    assert_eq!(finding.severity, Severity::Medium);
    assert_eq!(result.worst_status(), VerdictStatus::Caveat);
}

#[test]
fn contract_invariants_min_max_required_tools_and_zero_results() {
    let detector = Tier1Detector::default();

    // 1. min_output_count (inferred from final_output.leads when output_item_count is None) + missing required tool
    let mut sp = make_span("s1", "wrapper", SpanKind::Tool, 1, SpanStatus::Ok, None, None, None);
    sp.attributes
        .insert("gen_ai.tool.name".to_string(), json!("CRM_Search"));

    let run_low = make_run(
        Uuid::new_v4(),
        RunStatus::Ok,
        vec![sp],
        json!({"leads": [{"id": 1}, {"id": 2}]}),
        None,
    );

    let contract_min = make_contract(
        ContractInvariants {
            min_output_count: Some(10),
            max_output_count: Some(500),
            required_tools: vec!["crm_search".to_string(), "enrich_contacts".to_string()],
            disallow_zero_results: true,
            ..Default::default()
        },
        CriticPolicy::OnFlagOnly,
    );

    let res_low = detector.analyze(&run_low, Some(&contract_min), &[]);
    assert_eq!(res_low.findings.len(), 2);
    assert!(res_low.findings.iter().any(|f| {
        f.code == FailureCode::ContractInvariantViolation
            && f.severity == Severity::High
            && f.evidence["invariant"] == "min_output_count"
            && f.evidence["observed"] == 2
    }));
    assert!(res_low.findings.iter().any(|f| {
        f.code == FailureCode::ContractInvariantViolation
            && f.severity == Severity::High
            && f.evidence["invariant"] == "required_tools"
            && f.evidence["required_tool"] == "enrich_contacts"
    }));

    // 2. max_output_count violation -> Medium, confidence 0.90
    let run_high = make_run(
        Uuid::new_v4(),
        RunStatus::Ok,
        vec![
            make_span("s1", "crm_search", SpanKind::Tool, 1, SpanStatus::Ok, None, None, None),
            make_span("s2", "enrich_contacts", SpanKind::Tool, 2, SpanStatus::Ok, None, None, None),
        ],
        json!({"summary": "Too many"}),
        Some(600),
    );
    let res_high = detector.analyze(&run_high, Some(&contract_min), &[]);
    assert_eq!(res_high.findings.len(), 1);
    assert_eq!(res_high.findings[0].code, FailureCode::ContractInvariantViolation);
    assert_eq!(res_high.findings[0].severity, Severity::Medium);
    assert_eq!(res_high.findings[0].confidence, 0.90);
    assert_eq!(res_high.findings[0].evidence["invariant"], "max_output_count");

    // 3. disallow_zero_results -> ZeroResultAnomaly
    let run_zero = make_run(
        Uuid::new_v4(),
        RunStatus::Ok,
        vec![
            make_span("s1", "crm_search", SpanKind::Tool, 1, SpanStatus::Ok, None, None, None),
            make_span("s2", "enrich_contacts", SpanKind::Tool, 2, SpanStatus::Ok, None, None, None),
        ],
        json!({"items": []}),
        None,
    );
    let contract_zero = make_contract(
        ContractInvariants {
            disallow_zero_results: true,
            ..Default::default()
        },
        CriticPolicy::OnFlagOnly,
    );
    let res_zero = detector.analyze(&run_zero, Some(&contract_zero), &[]);
    assert_eq!(res_zero.findings.len(), 1);
    assert_eq!(res_zero.findings[0].code, FailureCode::ZeroResultAnomaly);
    assert_eq!(res_zero.findings[0].severity, Severity::High);
    assert_eq!(res_zero.findings[0].confidence, 0.92);

    // 4. max_swallowed_errors tolerance
    let run_one_err = make_run(
        Uuid::new_v4(),
        RunStatus::Ok,
        vec![make_span(
            "s1",
            "optional_lookup",
            SpanKind::Tool,
            1,
            SpanStatus::Error,
            None,
            None,
            Some(SpanError {
                message: "not found".to_string(),
                code: None,
                http_status: Some(404),
            }),
        )],
        json!({"summary": "Done"}),
        Some(5),
    );
    let contract_tolerate = make_contract(
        ContractInvariants {
            max_swallowed_errors: 1,
            ..Default::default()
        },
        CriticPolicy::OnFlagOnly,
    );
    let res_tol = detector.analyze(&run_one_err, Some(&contract_tolerate), &[]);
    assert!(res_tol.findings.is_empty());
}

#[test]
fn critic_policy_controls_escalation_deterministically() {
    let detector = Tier1Detector::new(DetectorConfig::default());

    let low_roll_id = Uuid::from_bytes([0x00, 0x00, 0x00, 0x00, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1]);
    let high_roll_id = Uuid::from_bytes([0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0, 0, 0, 0, 0, 0, 0, 1]);

    let healthy_low = make_run(low_roll_id, RunStatus::Ok, vec![], json!({"ok": true}), Some(10));
    let healthy_high = make_run(high_roll_id, RunStatus::Ok, vec![], json!({"ok": true}), Some(10));
    let flagged_run = make_run(
        high_roll_id,
        RunStatus::Ok,
        vec![make_span(
            "s1",
            "tool_a",
            SpanKind::Tool,
            1,
            SpanStatus::Error,
            None,
            None,
            Some(SpanError {
                message: "boom".to_string(),
                code: None,
                http_status: Some(500),
            }),
        )],
        json!({"summary": "ok"}),
        Some(10),
    );

    // Never: false even when flagged
    let never = make_contract(ContractInvariants::default(), CriticPolicy::Never);
    assert!(!detector.analyze(&flagged_run, Some(&never), &[]).should_escalate_to_critic);
    assert!(!detector.analyze(&healthy_low, Some(&never), &[]).should_escalate_to_critic);

    // Always: true even when healthy
    let always = make_contract(ContractInvariants::default(), CriticPolicy::Always);
    assert!(detector.analyze(&healthy_high, Some(&always), &[]).should_escalate_to_critic);

    // OnFlagOnly
    let on_flag = make_contract(ContractInvariants::default(), CriticPolicy::OnFlagOnly);
    assert!(!detector.analyze(&healthy_low, Some(&on_flag), &[]).should_escalate_to_critic);
    assert!(detector.analyze(&flagged_run, Some(&on_flag), &[]).should_escalate_to_critic);

    // SamplePct { pct: 0.5 }: deterministic roll splits low vs high UUID prefix
    let sample_half = make_contract(
        ContractInvariants::default(),
        CriticPolicy::SamplePct { pct: 0.5 },
    );
    assert!(detector.analyze(&healthy_low, Some(&sample_half), &[]).should_escalate_to_critic);
    assert!(!detector.analyze(&healthy_high, Some(&sample_half), &[]).should_escalate_to_critic);
    // Still escalates on flagged even with high roll
    assert!(detector.analyze(&flagged_run, Some(&sample_half), &[]).should_escalate_to_critic);

    // SamplePct { pct: 1.0 } must escalate even for max UUID bytes (roll strictly < 1.0)
    let sample_all = make_contract(
        ContractInvariants::default(),
        CriticPolicy::SamplePct { pct: 1.0 },
    );
    assert!(detector.analyze(&healthy_high, Some(&sample_all), &[]).should_escalate_to_critic);

    // SamplePct { pct: 0.0 } must not escalate on healthy even for min UUID bytes (roll >= 0.0)
    let sample_none = make_contract(
        ContractInvariants::default(),
        CriticPolicy::SamplePct { pct: 0.0 },
    );
    assert!(!detector.analyze(&healthy_low, Some(&sample_none), &[]).should_escalate_to_critic);
}

#[test]
fn healthy_control_run_returns_healthy_verdict() {
    let detector = Tier1Detector::default();
    let baseline = make_baseline_samples(&[940, 955, 960, 945, 950, 952], 2);

    let page1 = make_span(
        "sp_1",
        "crm.search_leads",
        SpanKind::Tool,
        1,
        SpanStatus::Ok,
        Some(json!({"limit": 500})),
        Some(json!({"returned": 500, "total": 960, "has_more": true, "next_cursor": "cur_2"})),
        None,
    );
    let page2 = make_span(
        "sp_2",
        "crm.search_leads",
        SpanKind::Tool,
        2,
        SpanStatus::Ok,
        Some(json!({"cursor": "cur_2", "limit": 500})),
        Some(json!({"returned": 460, "total": 960, "has_more": false, "next_cursor": null})),
        None,
    );

    let run = make_run(
        Uuid::new_v4(),
        RunStatus::Ok,
        vec![page1, page2],
        json!({"summary": "Prepared outreach for 960 enterprise leads"}),
        Some(960),
    );

    let contract = make_contract(
        ContractInvariants {
            min_output_count: Some(500),
            max_output_count: Some(1500),
            required_tools: vec!["crm.search_leads".to_string()],
            max_swallowed_errors: 0,
            require_pagination_exhaustion: true,
            disallow_zero_results: true,
        },
        CriticPolicy::OnFlagOnly,
    );

    let result = detector.analyze(&run, Some(&contract), &baseline);
    assert!(
        result.findings.is_empty(),
        "expected healthy run, got findings: {:?}",
        result.findings
    );
    assert_eq!(result.worst_status(), VerdictStatus::Healthy);
    assert!(!result.should_escalate_to_critic);

    let snap = result.baseline_snapshot.as_ref().expect("expected snapshot");
    assert_eq!(snap.metric, "output_item_count");
    assert_eq!(snap.observed, 960.0);
    assert!(snap.modified_z.is_finite());
}

#[test]
fn pagination_page2_retry_recovery_clears_both_swallowed_error_and_truncation() {
    let detector = Tier1Detector::default();

    let p1 = make_span(
        "sp_1",
        "crm.list",
        SpanKind::Tool,
        1,
        SpanStatus::Ok,
        Some(json!({"limit": 50})),
        Some(json!({"returned": 50, "total": 90, "has_more": true, "next_cursor": "c2"})),
        None,
    );
    let p2_fail = make_span(
        "sp_2",
        "crm.list",
        SpanKind::Tool,
        2,
        SpanStatus::Error,
        Some(json!({"cursor": "c2", "limit": 50})),
        None,
        Some(SpanError {
            message: "HTTP 429 rate limited".to_string(),
            code: None,
            http_status: Some(429),
        }),
    );
    let p2_retry_ok = make_span(
        "sp_3",
        "crm.list",
        SpanKind::Tool,
        3,
        SpanStatus::Ok,
        Some(json!({"cursor": "c2", "limit": 50})),
        Some(json!({"returned": 40, "total": 90, "has_more": false, "next_cursor": null})),
        None,
    );

    let run = make_run(
        Uuid::new_v4(),
        RunStatus::Ok,
        vec![p1, p2_fail, p2_retry_ok],
        json!({"summary": "Fetched all 90 leads"}),
        Some(90),
    );

    let result = detector.analyze(&run, None, &[]);
    assert!(
        result.findings.is_empty(),
        "retried and exhausted page 2 should produce no findings, got: {:?}",
        result.findings
    );
    assert_eq!(result.worst_status(), VerdictStatus::Healthy);
}

#[test]
fn critical_risk_tier_escalates_swallowed_error_to_critical() {
    let detector = Tier1Detector::default();

    let failed_span = make_span(
        "sp_1",
        "wire_approval_check",
        SpanKind::Tool,
        1,
        SpanStatus::Ok,
        None,
        Some(json!({"success": false, "error": "compliance service unavailable"})),
        None,
    );

    let run = make_run(
        Uuid::new_v4(),
        RunStatus::Ok,
        vec![failed_span],
        json!({"summary": "Approved transfer"}),
        Some(1),
    );

    let mut contract = make_contract(ContractInvariants::default(), CriticPolicy::OnFlagOnly);
    contract.risk_tier = RiskTier::Critical;

    let result = detector.analyze(&run, Some(&contract), &[]);
    let finding = result
        .findings
        .iter()
        .find(|f| f.code == FailureCode::SwallowedToolError)
        .expect("expected SwallowedToolError");
    assert_eq!(finding.severity, Severity::Critical);
    assert_eq!(finding.confidence, 0.95);
}

#[test]
fn narrow_mission_contract_does_not_hide_unrelated_silent_failures() {
    let detector = Tier1Detector::default();

    let swallowed = make_span(
        "sp_err",
        "crm.list",
        SpanKind::Tool,
        1,
        SpanStatus::Ok,
        None,
        Some(json!({"success": false, "error": "upstream timeout"})),
        None,
    );
    let truncated = make_span(
        "sp_page",
        "billing.list",
        SpanKind::Tool,
        2,
        SpanStatus::Ok,
        None,
        Some(json!({"returned": 10, "total": 80, "has_more": true, "next_cursor": "page-2"})),
        None,
    );
    let run = make_run(
        Uuid::new_v4(),
        RunStatus::Ok,
        vec![swallowed, truncated],
        json!({"summary": "Refund window looks fine"}),
        Some(10),
    );

    let mut contract = make_contract(ContractInvariants::default(), CriticPolicy::OnFlagOnly);
    contract.mission = "Only refund orders that are still inside the 30-day window.".to_string();
    contract.clauses = vec![MissionClause {
        name: "Chargebacks".to_string(),
        instructions: "Never acknowledge a chargeback without the processor case id.".to_string(),
        risk_tier: RiskTier::High,
    }];

    let result = detector.analyze(&run, Some(&contract), &[]);
    assert!(
        result
            .findings
            .iter()
            .any(|f| f.code == FailureCode::SwallowedToolError),
        "a refund mission must not hide a swallowed tool error: {:?}",
        result.findings
    );
    assert!(
        result
            .findings
            .iter()
            .any(|f| f.code == FailureCode::SilentPaginationTruncation),
        "a refund mission must not hide cut-off pagination: {:?}",
        result.findings
    );
    assert!(result.should_escalate_to_critic);
}

#[test]
fn run_status_error_does_not_emit_silent_failure_findings() {
    let detector = Tier1Detector::default();
    let baseline = make_baseline_samples(&[100, 102, 98, 101, 99], 8);

    let p1 = make_span(
        "sp_1",
        "crm.search",
        SpanKind::Tool,
        1,
        SpanStatus::Ok,
        None,
        Some(json!({"returned": 10, "total": 100, "has_more": true, "next_cursor": "c2"})),
        None,
    );
    let p2 = make_span(
        "sp_2",
        "crm.search",
        SpanKind::Tool,
        2,
        SpanStatus::Error,
        Some(json!({"cursor": "c2"})),
        None,
        Some(SpanError {
            message: "HTTP 500".to_string(),
            code: None,
            http_status: Some(500),
        }),
    );

    let run = make_run(
        Uuid::new_v4(),
        RunStatus::Error,
        vec![p1, p2],
        json!({"summary": "Failed"}),
        None,
    );

    let result = detector.analyze(&run, None, &baseline);
    assert!(
        result.findings.is_empty(),
        "explicit RunStatus::Error should not emit silent tool/pagination/premature-termination findings, got: {:?}",
        result.findings
    );
}

#[test]
fn detector_config_serde_defaults_and_custom_thresholds() {
    let parsed: DetectorConfig = serde_json::from_str("{}").expect("default serde deserialize");
    assert_eq!(parsed, DetectorConfig::default());
    assert_eq!(parsed.min_baseline_samples, 5);
    assert_eq!(parsed.z_score_threshold, 3.5);
    assert_eq!(parsed.drop_ratio_threshold, 0.40);

    let custom = DetectorConfig {
        min_baseline_samples: 3,
        z_score_threshold: 2.0,
        drop_ratio_threshold: 0.60,
    };
    let detector = Tier1Detector::new(custom.clone());
    assert_eq!(detector.config(), &custom);

    let baseline = make_baseline_samples(&[100, 102, 98], 2);
    let run = make_run(
        Uuid::new_v4(),
        RunStatus::Ok,
        vec![],
        json!({"summary": "Done"}),
        Some(50),
    );
    let result = detector.analyze(&run, None, &baseline);
    assert!(result
        .findings
        .iter()
        .any(|f| f.code == FailureCode::BaselineVolumeDrop));
}

#[test]
fn semantic_drift_contract_proposal_samples_a_quarter_of_runs_not_all() {
    use fm_core::{AnalyzedRun, EngineeringReport, OperatorReport, RunReport, Tier1Result};
    use fm_detect::propose_contract_from_failure;

    let run = make_run(
        Uuid::new_v4(),
        RunStatus::Ok,
        Vec::new(),
        json!({ "accounts": [] }),
        Some(8),
    );
    let report = RunReport {
        run_id: run.id,
        status: VerdictStatus::SilentFailure,
        operator: OperatorReport {
            badge: "Silent Failure Detected".to_string(),
            what_happened: String::new(),
            impact: String::new(),
            next_step: String::new(),
        },
        engineering: EngineeringReport {
            failure_codes: vec![FailureCode::SemanticConstraintDrift],
            severity: Severity::High,
            confidence: 0.9,
            evidence_summary: String::new(),
            span_ids: Vec::new(),
            baseline: None,
            tier1_findings: Vec::new(),
            critic: None,
            redaction_summary: RedactionSummary::default(),
            identity: run.identity.clone(),
        },
        generated_at: base_time(),
    };
    let analyzed = AnalyzedRun {
        run,
        tier1: Tier1Result::healthy(),
        critic: None,
        report,
    };
    let existing = make_contract(ContractInvariants::default(), CriticPolicy::OnFlagOnly);

    let proposal = propose_contract_from_failure(&analyzed, Some(&existing), &[]);

    // `pct` is a 0.0-1.0 fraction (clamped in `should_run_critic`), so 25% must be stored as 0.25.
    assert_eq!(
        proposal.proposed_contract.critic_policy,
        CriticPolicy::SamplePct { pct: 0.25 }
    );
    assert!(proposal.proposed_contract.should_run_critic(false, 0.10));
    assert!(
        !proposal.proposed_contract.should_run_critic(false, 0.50),
        "a 25% sample must not escalate every clean run to the critic"
    );
    assert!(proposal.rationale.iter().any(|r| r.contains("25%")));
}
