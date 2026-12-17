use chrono::{Duration, TimeZone, Utc};
use fm_core::{
    AnalyzedRun, BaselineSnapshot, ContractInvariants, CriticPolicy, CriticVerdict,
    DataClassification, DeploymentMode, FailureCode, Finding, MissionContract, OperatorReport,
    RedactedRun, RedactionSummary, RiskTier, RunCoverage, RunIdentity, RunStatus, Severity, Span,
    SpanError, SpanKind, SpanStatus, Tier1Result, UnredactedRun, VerdictStatus,
};
use fm_redact::Redactor;
use fm_report::{
    render_cli_operator_caveat, render_engineering_markdown, render_generic_webhook_payload,
    render_incident_bundle_json, render_operator_markdown, render_operator_markdown_with_rules,
    render_slack_webhook_payload,
    ReportEngine,
};
use serde_json::{json, Map};
use uuid::Uuid;

const FORBIDDEN_OPERATOR_JARGON: &[&str] = &[
    "z-score",
    "z_score",
    "modified_z",
    "MAD",
    "HTTP 429",
    "HTTP 504",
    "HTTP 500",
    "span_id",
    "JSON",
    "json",
    "SILENT_PAGINATION_TRUNCATION",
    "SWALLOWED_TOOL_ERROR",
    "BASELINE_VOLUME_DROP",
    "SEMANTIC_CONSTRAINT_DRIFT",
    "CONTRACT_INVARIANT_VIOLATION",
    "ZERO_RESULT_ANOMALY",
    "PREMATURE_TERMINATION",
    "stack trace",
    "traceback",
    "RPC",
];

fn assert_jargon_free_text(text: &str, context: &str) {
    for needle in FORBIDDEN_OPERATOR_JARGON {
        assert!(
            !text.contains(needle),
            "Forbidden engineering jargon `{needle}` leaked into {context}: {text}"
        );
    }
    // Also verify case-insensitive forms for key terms.
    let lower = text.to_ascii_lowercase();
    for needle in ["z-score", "span_id", "http 429", "http 504", "json", "traceback"] {
        assert!(
            !lower.contains(needle),
            "Forbidden engineering jargon `{needle}` (case-insensitive) leaked into {context}: {text}"
        );
    }
}

fn assert_operator_report_jargon_free(op: &OperatorReport) {
    assert_jargon_free_text(&op.badge, "operator.badge");
    assert_jargon_free_text(&op.what_happened, "operator.what_happened");
    assert_jargon_free_text(&op.impact, "operator.impact");
    assert_jargon_free_text(&op.next_step, "operator.next_step");
}

fn make_identity(
    department_id: &str,
    user_id: &str,
    host_id: &str,
    agent_id: &str,
    mode: DeploymentMode,
    model: Option<&str>,
) -> RunIdentity {
    RunIdentity {
        department_id: department_id.to_string(),
        user_id: user_id.to_string(),
        host_id: host_id.to_string(),
        agent_id: agent_id.to_string(),
        deployment_mode: mode,
        agent_version: Some("1.4.2".to_string()),
        model: model.map(str::to_string),
    }
}

fn build_outbound_sales_scenario() -> (RedactedRun, MissionContract, Tier1Result) {
    let t0 = Utc.with_ymd_and_hms(2026, 12, 9, 14, 0, 0).unwrap();
    let run_id = Uuid::parse_str("11111111-2222-4333-8444-555555555555").unwrap();

    let mut unredacted = UnredactedRun {
        id: run_id,
        identity: make_identity(
            "sales",
            "alice@acme.io",
            "macbook-sales-01",
            "outbound-sales",
            DeploymentMode::Local,
            Some("gpt-4o"),
        ),
        started_at: t0,
        ended_at: t0 + Duration::milliseconds(1850),
        status: RunStatus::Ok,
        spans: vec![
            // Deliberately store page 2 before page 1 to test chronological sorting in timeline.
            Span {
                id: "span-page-2".to_string(),
                parent_id: Some("span-root".to_string()),
                name: "crm.search_leads".to_string(),
                kind: SpanKind::Http,
                started_at: t0 + Duration::milliseconds(600),
                ended_at: t0 + Duration::milliseconds(920),
                status: SpanStatus::Error,
                input: Some(json!({ "region": "US", "cursor": "cur_page_2", "limit": 10 })),
                output: Some(json!({ "error": "rate limit exceeded", "status_code": 429 })),
                attributes: Map::new(),
                error: Some(SpanError {
                    message: "CRM API rate limited".to_string(),
                    code: Some("RATE_LIMITED".to_string()),
                    http_status: Some(429),
                }),
            },
            Span {
                id: "span-page-1".to_string(),
                parent_id: Some("span-root".to_string()),
                name: "crm.search_leads".to_string(),
                kind: SpanKind::Http,
                started_at: t0 + Duration::milliseconds(100),
                ended_at: t0 + Duration::milliseconds(480),
                status: SpanStatus::Ok,
                input: Some(json!({ "region": "US", "limit": 10 })),
                output: Some(json!({
                    "leads": ["Acme", "Globex"],
                    "returned": 10,
                    "total": 1000,
                    "has_more": true,
                    "next_cursor": "cur_page_2"
                })),
                attributes: Map::new(),
                error: None,
            },
        ],
        final_output: json!({
            "summary": "Found 10 qualified US leads.",
            "leads_count": 10
        }),
        output_item_count: Some(10),
        token_count: Some(1240),
        mission_override: None,
        attributes: Map::new(),
    };
    let _ = &mut unredacted;

    let run = Redactor::with_stage("local_ingress").scrub(unredacted);

    let contract = MissionContract {
        agent_id: "outbound-sales".to_string(),
        mission: "Retrieve all matching US enterprise leads from CRM.".to_string(),
        department: "sales".to_string(),
        risk_tier: RiskTier::High,
        data_classification: DataClassification::Standard,
        invariants: ContractInvariants {
            min_output_count: Some(100),
            max_output_count: None,
            required_tools: vec!["crm.search_leads".to_string()],
            max_swallowed_errors: 0,
            require_pagination_exhaustion: true,
            disallow_zero_results: true,
        },
        critic_policy: CriticPolicy::OnFlagOnly,
        ..Default::default()
    };

    let baseline = BaselineSnapshot {
        metric: "output_item_count".to_string(),
        observed: 10.0,
        median: 950.0,
        mad: 35.0,
        modified_z: -18.10,
        sample_size: 6,
    };

    let tier1 = Tier1Result {
        coverage: None,
        findings: vec![
            Finding {
                code: FailureCode::SilentPaginationTruncation,
                severity: Severity::Critical,
                confidence: 0.96,
                message: "Tool 'crm.search_leads' returned 10 of 1000 items without exhausting pagination".to_string(),
                span_ids: vec!["span-page-1".to_string(), "span-page-2".to_string()],
                evidence: json!({
                    "tool": "crm.search_leads",
                    "returned": 10,
                    "total": 1000,
                    "has_more": true,
                    "follow_up_attempted": true,
                    "follow_up_succeeded": false
                }),
            },
            Finding {
                code: FailureCode::SwallowedToolError,
                severity: Severity::High,
                confidence: 0.95,
                message: "Agent reported OK despite 1 unrecovered HTTP 429 error in [crm.search_leads]".to_string(),
                span_ids: vec!["span-page-2".to_string()],
                evidence: json!({
                    "swallowed_count": 1,
                    "http_statuses": [429],
                    "tools": ["crm.search_leads"]
                }),
            },
            Finding {
                code: FailureCode::BaselineVolumeDrop,
                severity: Severity::Critical,
                confidence: 0.99,
                message: "Output volume dropped 98.9% below baseline median (10 vs median 950.0, modified z=-18.10, n=6)".to_string(),
                span_ids: vec![],
                evidence: json!({
                    "metric": "output_item_count",
                    "observed": 10.0,
                    "median": 950.0,
                    "mad": 35.0,
                    "modified_z": -18.10,
                    "sample_size": 6
                }),
            },
        ],
        baseline_snapshot: Some(baseline),
        should_escalate_to_critic: true,
    };

    (run, contract, tier1)
}

#[test]
fn outbound_sales_10_vs_1000_dual_audience_and_renderers() {
    let (run, contract, tier1) = build_outbound_sales_scenario();
    let report = ReportEngine::generate(&run, Some(&contract), &tier1, None);

    // Overall status & operator badge.
    assert_eq!(report.run_id, run.id);
    assert_eq!(report.status, VerdictStatus::SilentFailure);
    assert_eq!(report.operator.badge, "Silent Failure Detected");

    // Operator report: plain-English numbers (10 vs ~950) and ZERO engineering jargon.
    assert_operator_report_jargon_free(&report.operator);
    assert!(report.operator.what_happened.contains("outbound-sales"));
    assert!(report.operator.what_happened.contains("10"));
    assert!(report.operator.what_happened.contains("950"));
    assert!(
        report.operator.impact.to_ascii_lowercase().contains("incomplete"),
        "impact should explain incompleteness: {}",
        report.operator.impact
    );
    assert!(report.operator.next_step.contains("Send to Engineering"));
    assert!(report.operator.next_step.contains("Confirm Failure"));
    assert!(report.operator.next_step.contains("This Was Expected"));

    // Engineering report: taxonomy, severity, confidence, span deduplication, baseline, identity.
    let eng = &report.engineering;
    assert_eq!(
        eng.failure_codes,
        vec![
            FailureCode::SilentPaginationTruncation,
            FailureCode::SwallowedToolError,
            FailureCode::BaselineVolumeDrop,
        ]
    );
    assert_eq!(eng.severity, Severity::Critical);
    assert!((eng.confidence - 0.99).abs() < 1e-9);
    assert_eq!(eng.span_ids, vec!["span-page-1", "span-page-2"]);
    assert_eq!(eng.identity.agent_id, "outbound-sales");
    assert_eq!(eng.identity.department_id, "sales");
    assert_eq!(eng.identity.host_id, "macbook-sales-01");
    assert_eq!(eng.identity.model.as_deref(), Some("gpt-4o"));
    assert!(eng.baseline.is_some());

    // Evidence summary must contain technical details.
    assert!(eng.evidence_summary.contains("SILENT_PAGINATION_TRUNCATION"));
    assert!(eng.evidence_summary.contains("SWALLOWED_TOOL_ERROR"));
    assert!(eng.evidence_summary.contains("BASELINE_VOLUME_DROP"));
    assert!(eng.evidence_summary.contains("agent=outbound-sales"));
    assert!(eng.evidence_summary.contains("dept=sales"));
    assert!(eng.evidence_summary.contains("host=macbook-sales-01"));
    assert!(eng.evidence_summary.contains("mode=local"));
    assert!(eng.evidence_summary.contains("model=gpt-4o"));
    assert!(eng.evidence_summary.contains("span-page-1"));
    assert!(eng.evidence_summary.contains("span-page-2"));
    assert!(eng.evidence_summary.contains("HTTP 429"));
    assert!(eng.evidence_summary.contains("RATE_LIMITED"));
    assert!(eng
        .evidence_summary
        .contains("output_item_count: 10 vs median 950.0, MAD=35.0, z=-18.10, n=6"));

    // Operator Markdown card: jargon-free and contains all sections.
    let op_md = render_operator_markdown(&report, &run);
    assert_jargon_free_text(&op_md, "operator_markdown");
    assert!(op_md.contains("Silent Failure Detected"));
    assert!(op_md.contains("outbound-sales"));
    assert!(op_md.contains("What Happened"));
    assert!(op_md.contains("Impact on Your Output"));
    assert!(op_md.contains("Suggested Next Step"));

    // Engineering Markdown bundle: contains metadata, baseline table, findings, and chronologically sorted timeline.
    let eng_md = render_engineering_markdown(&report, &run);
    assert!(eng_md.contains(&run.id.to_string()));
    assert!(eng_md.contains("SILENT_PAGINATION_TRUNCATION"));
    assert!(eng_md.contains("macbook-sales-01"));
    assert!(eng_md.contains("gpt-4o"));
    assert!(eng_md.contains("1.4.2"));
    assert!(eng_md.contains("1850ms"));
    assert!(eng_md.contains("Statistical Baseline Delta"));
    assert!(eng_md.contains("950.0"));
    assert!(eng_md.contains("35.0"));
    assert!(eng_md.contains("-18.10"));
    assert!(eng_md.contains("Tier-1 Rule Findings & Evidence"));
    assert!(eng_md.contains("Chronological Redacted Tool-I/O Timeline"));
    assert!(eng_md.contains("HTTP 429"));
    assert!(eng_md.contains("RATE_LIMITED"));
    // Verify chronological ordering: span-page-1 (+100ms) appears before span-page-2 (+600ms) in timeline.
    let timeline_section = eng_md
        .split("## Chronological Redacted Tool-I/O Timeline")
        .nth(1)
        .expect("timeline section present");
    let pos1 = timeline_section
        .find("span-page-1")
        .expect("span-page-1 in timeline");
    let pos2 = timeline_section
        .find("span-page-2")
        .expect("span-page-2 in timeline");
    assert!(
        pos1 < pos2,
        "Timeline spans must be sorted chronologically (span-page-1 before span-page-2)"
    );

    // CLI operator caveat banner: jargon-free, SilentFailure banner, contains run ID & badge.
    let cli = render_cli_operator_caveat(&report);
    assert_jargon_free_text(&cli, "cli_operator_caveat");
    assert!(cli.contains("[!!]"));
    assert!(cli.contains("Silent Failure Detected"));
    assert!(cli.contains(&run.id.to_string()));
    assert!(cli.contains("What happened:"));
    assert!(cli.contains("Impact:"));
    assert!(cli.contains("Next step:"));

    // Slack Block Kit payload WITHOUT dashboard URL.
    let slack_no_url = render_slack_webhook_payload(&report, &run, None);
    assert!(slack_no_url["text"]
        .as_str()
        .unwrap()
        .contains("Silent Failure Detected"));
    let blocks_no_url = slack_no_url["blocks"].as_array().unwrap();
    assert_eq!(blocks_no_url.len(), 4);
    assert_eq!(blocks_no_url[0]["type"], "header");
    assert!(blocks_no_url[0]["text"]["text"]
        .as_str()
        .unwrap()
        .contains("outbound-sales"));
    assert_eq!(blocks_no_url[1]["type"], "section");
    assert_jargon_free_text(
        blocks_no_url[1]["text"]["text"].as_str().unwrap(),
        "slack_operator_block",
    );
    assert_eq!(blocks_no_url[2]["type"], "divider");
    assert_eq!(blocks_no_url[3]["type"], "section");
    let slack_eng_text = blocks_no_url[3]["text"]["text"].as_str().unwrap();
    assert!(slack_eng_text.contains("SILENT_PAGINATION_TRUNCATION"));
    assert!(slack_eng_text.contains("MAD=35.0"));
    assert!(!slack_no_url.to_string().contains("Open Incident"));

    // Slack Block Kit payload WITH dashboard URL.
    let url = "https://fm.acme.io/runs/11111111-2222-4333-8444-555555555555";
    let slack_with_url = render_slack_webhook_payload(&report, &run, Some(url));
    let blocks_with_url = slack_with_url["blocks"].as_array().unwrap();
    assert_eq!(blocks_with_url.len(), 5);
    assert_eq!(blocks_with_url[4]["type"], "context");
    assert!(blocks_with_url[4]["elements"][0]["text"]
        .as_str()
        .unwrap()
        .contains(url));

    // Whitespace-only dashboard URL is treated as None.
    let slack_blank_url = render_slack_webhook_payload(&report, &run, Some("   "));
    assert_eq!(slack_blank_url["blocks"].as_array().unwrap().len(), 4);

    // Machine-readable JSON incident bundle & generic webhook payload.
    let analyzed = AnalyzedRun {
        run: run.clone(),
        tier1: tier1.clone(),
        critic: None,
        report: report.clone(),
    };

    let bundle_json = render_incident_bundle_json(&analyzed);
    assert_eq!(bundle_json["schema_version"], "1.0");
    assert_eq!(bundle_json["run_id"], json!(run.id));
    assert_eq!(bundle_json["status"], "silent_failure");
    assert!(bundle_json.get("generated_at").is_some());
    assert!(bundle_json.get("operator").is_some());
    assert!(bundle_json.get("engineering").is_some());
    assert!(bundle_json.get("run").is_some());
    assert!(bundle_json.get("tier1").is_some());
    assert!(bundle_json.get("critic").is_some());

    let webhook = render_generic_webhook_payload(&analyzed);
    assert_eq!(webhook["event"], "failuremode.run.analyzed");
    assert_eq!(webhook["verdict"], "silent_failure");
    assert_eq!(webhook["run_id"], json!(run.id));
    assert_eq!(webhook["identity"]["agent_id"], "outbound-sales");
    assert!(webhook.get("operator").is_some());
    assert!(webhook.get("engineering").is_some());
    assert!(webhook.get("redaction_summary").is_some());
}

#[test]
fn crypto_treasury_swallowed_rpc_timeout_and_redaction_leak_proof() {
    let raw_evm_key = "0x4c0883a69102937d6231471b5dbb6204fe5129617082792ae468d01a3f362318";
    let raw_seed_phrase =
        "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";

    let t0 = Utc.with_ymd_and_hms(2026, 12, 9, 15, 30, 0).unwrap();
    let unredacted = UnredactedRun {
        id: Uuid::new_v4(),
        identity: make_identity(
            "treasury",
            "ops-lead@acme.io",
            "treasury-runner-01",
            "crypto-treasury",
            DeploymentMode::Cloud,
            Some("claude-sonnet-4"),
        ),
        started_at: t0,
        ended_at: t0 + Duration::milliseconds(5120),
        status: RunStatus::Ok,
        spans: vec![Span {
            id: "span-rpc-1".to_string(),
            parent_id: None,
            name: "eth_getLogs".to_string(),
            kind: SpanKind::Tool,
            started_at: t0 + Duration::milliseconds(50),
            ended_at: t0 + Duration::milliseconds(5050),
            status: SpanStatus::Error,
            input: Some(json!({
                "signer_key": raw_evm_key,
                "backup_mnemonic": raw_seed_phrase,
                "contract": "0x0000000000000000000000000000000000000001"
            })),
            output: Some(json!({
                "jsonrpc": "2.0",
                "error": { "code": -32000, "message": "upstream RPC request timed out" }
            })),
            attributes: Map::new(),
            error: Some(SpanError {
                message: format!("RPC timeout while signing with {raw_evm_key}"),
                code: Some("RPC_TIMEOUT".to_string()),
                http_status: Some(504),
            }),
        }],
        final_output: json!({
            "status": "all clear",
            "anomalies": []
        }),
        output_item_count: Some(0),
        token_count: Some(620),
        mission_override: None,
        attributes: Map::new(),
    };

    // Enforce real compile-time redaction boundary via fm-redact.
    let redacted = Redactor::with_stage("cloud_ingress").scrub(unredacted);
    assert!(
        redacted.redaction_summary.secrets_scrubbed >= 2,
        "expected >= 2 scrubbed secrets, got {:?}",
        redacted.redaction_summary
    );
    assert!(redacted
        .redaction_summary
        .categories
        .iter()
        .any(|c| c == "EVM_PRIVKEY"));
    assert!(redacted
        .redaction_summary
        .categories
        .iter()
        .any(|c| c == "SEED_PHRASE"));

    let tier1 = Tier1Result {
        coverage: None,
        findings: vec![Finding {
            code: FailureCode::SwallowedToolError,
            severity: Severity::Critical,
            confidence: 0.95,
            message: "Agent reported OK despite 1 unrecovered timeout error in [eth_getLogs]"
                .to_string(),
            span_ids: vec!["span-rpc-1".to_string()],
            evidence: json!({
                "swallowed_count": 1,
                "tools": ["eth_getLogs"],
                "http_statuses": [504],
                "error_messages": ["upstream RPC request timed out"]
            }),
        }],
        baseline_snapshot: None,
        should_escalate_to_critic: true,
    };

    let report = ReportEngine::generate(&redacted, None, &tier1, None);

    // Operator report warns strongly against trusting empty/0-anomaly result and leaks zero jargon.
    assert_eq!(report.status, VerdictStatus::SilentFailure);
    assert_eq!(report.operator.badge, "Silent Failure Detected");
    assert_operator_report_jargon_free(&report.operator);
    assert!(report.operator.what_happened.contains("crypto-treasury"));
    assert!(
        report
            .operator
            .impact
            .to_ascii_lowercase()
            .contains("cannot be trusted"),
        "impact should warn against trusting empty result: {}",
        report.operator.impact
    );

    // Engineering report contains SWALLOWED_TOOL_ERROR + redaction summary categories.
    let eng = &report.engineering;
    assert_eq!(eng.failure_codes, vec![FailureCode::SwallowedToolError]);
    assert_eq!(eng.severity, Severity::Critical);
    assert_eq!(eng.span_ids, vec!["span-rpc-1"]);
    assert!(eng.evidence_summary.contains("SWALLOWED_TOOL_ERROR"));
    assert!(eng.evidence_summary.contains("EVM_PRIVKEY"));
    assert!(eng.evidence_summary.contains("SEED_PHRASE"));
    assert!(eng.evidence_summary.contains("HTTP 504"));
    assert!(eng.evidence_summary.contains("RPC_TIMEOUT"));
    assert!(eng.redaction_summary.secrets_scrubbed >= 2);

    // Verify ZERO raw secrets leak into ANY rendered format.
    let analyzed = AnalyzedRun {
        run: redacted.clone(),
        tier1,
        critic: None,
        report: report.clone(),
    };

    let op_md = render_operator_markdown(&report, &redacted);
    let eng_md = render_engineering_markdown(&report, &redacted);
    let bundle_json = render_incident_bundle_json(&analyzed).to_string();
    let slack_json = render_slack_webhook_payload(
        &report,
        &redacted,
        Some("https://fm.acme.io/incidents/treasury"),
    )
    .to_string();
    let webhook_json = render_generic_webhook_payload(&analyzed).to_string();
    let cli = render_cli_operator_caveat(&report);

    for (name, payload) in [
        ("operator_markdown", op_md.as_str()),
        ("engineering_markdown", eng_md.as_str()),
        ("incident_bundle_json", bundle_json.as_str()),
        ("slack_webhook_payload", slack_json.as_str()),
        ("generic_webhook_payload", webhook_json.as_str()),
        ("cli_operator_caveat", cli.as_str()),
    ] {
        assert!(
            !payload.contains(raw_evm_key),
            "Raw EVM private key leaked in {name}!"
        );
        assert!(
            !payload.contains(raw_seed_phrase),
            "Raw BIP-39 seed phrase leaked in {name}!"
        );
    }

    assert!(eng_md.contains("EVM_PRIVKEY"));
    assert!(eng_md.contains("SEED_PHRASE"));
    assert!(eng_md.contains("[REDACTED:EVM_PRIVKEY]"));
    assert!(eng_md.contains("[REDACTED:SEED_PHRASE]"));
    assert!(slack_json.contains("EVM_PRIVKEY"));
    assert!(slack_json.contains("SEED_PHRASE"));
}

#[test]
fn semantic_goal_drift_critic_only_clean_tier1() {
    let t0 = Utc.with_ymd_and_hms(2026, 12, 9, 16, 0, 0).unwrap();
    let unredacted = UnredactedRun {
        id: Uuid::new_v4(),
        identity: make_identity(
            "growth",
            "sam@acme.io",
            "cloud-worker-09",
            "lead-qualifier",
            DeploymentMode::HubSynced,
            Some("gpt-4.1"),
        ),
        started_at: t0,
        ended_at: t0 + Duration::milliseconds(900),
        status: RunStatus::Ok,
        spans: vec![Span {
            id: "span-llm-1".to_string(),
            parent_id: None,
            name: "llm.rank_leads".to_string(),
            kind: SpanKind::Llm,
            started_at: t0 + Duration::milliseconds(20),
            ended_at: t0 + Duration::milliseconds(880),
            status: SpanStatus::Ok,
            input: Some(json!({ "requirement": "US companies with >500 employees" })),
            output: Some(json!({ "selected": ["Berlin GmbH", "Tokyo KK"] })),
            attributes: Map::new(),
            error: None,
        }],
        final_output: json!({ "leads": ["Berlin GmbH", "Tokyo KK"] }),
        output_item_count: Some(2),
        token_count: Some(410),
        mission_override: None,
        attributes: Map::new(),
    };
    let run = Redactor::default_strict().scrub(unredacted);

    let tier1 = Tier1Result::healthy();
    let critic = CriticVerdict {
        status: VerdictStatus::SilentFailure,
        failure_codes: vec![FailureCode::SemanticConstraintDrift],
        confidence: 0.91,
        operator_summary: "Your lead-qualifier agent returned companies located outside the US, missing your US-only requirement.".to_string(),
        engineering_diagnosis: "Output items ['Berlin GmbH', 'Tokyo KK'] violate mission geographic constraint (US-only) despite HTTP 200 and clean spans.".to_string(),
        offending_span_ids: vec!["span-llm-1".to_string()],
        provider: "anthropic/claude-opus-4".to_string(),
    };

    let report = ReportEngine::generate(&run, None, &tier1, Some(&critic));

    assert_eq!(report.status, VerdictStatus::SilentFailure);
    assert_eq!(report.operator.badge, "Silent Failure Detected");
    assert_operator_report_jargon_free(&report.operator);
    assert_eq!(
        report.operator.what_happened,
        "Your lead-qualifier agent returned companies located outside the US, missing your US-only requirement."
    );
    assert!(report
        .operator
        .impact
        .to_ascii_lowercase()
        .contains("manual review"));

    let eng = &report.engineering;
    assert_eq!(eng.failure_codes, vec![FailureCode::SemanticConstraintDrift]);
    assert_eq!(eng.severity, Severity::High);
    assert!((eng.confidence - 0.91).abs() < 1e-9);
    assert_eq!(eng.span_ids, vec!["span-llm-1"]);
    assert!(eng.critic.is_some());
    assert!(eng.evidence_summary.contains("SEMANTIC_CONSTRAINT_DRIFT"));
    assert!(eng.evidence_summary.contains("anthropic/claude-opus-4"));
    assert!(eng.evidence_summary.contains("mode=hub_synced"));

    let eng_md = render_engineering_markdown(&report, &run);
    assert!(eng_md.contains("Tier-2 Critic Ledger"));
    assert!(eng_md.contains("anthropic/claude-opus-4"));
    assert!(eng_md.contains("SEMANTIC_CONSTRAINT_DRIFT"));

    // Verify jargon-contaminated critic operator_summary is rejected and replaced with clean fallback.
    let noisy_critic = CriticVerdict {
        operator_summary: "Detected SEMANTIC_CONSTRAINT_DRIFT in JSON payload on span_id span-llm-1 (HTTP 429, z-score -5.2, MAD=1.0).".to_string(),
        ..critic
    };
    let sanitized_report = ReportEngine::generate(&run, None, &tier1, Some(&noisy_critic));
    assert_operator_report_jargon_free(&sanitized_report.operator);
    assert!(sanitized_report
        .operator
        .what_happened
        .contains("missed one or more of your stated requirements"));
}

#[test]
fn healthy_control_run_and_caveat_distinction() {
    let t0 = Utc.with_ymd_and_hms(2026, 12, 9, 17, 0, 0).unwrap();
    let unredacted = UnredactedRun {
        id: Uuid::new_v4(),
        identity: make_identity(
            "support",
            "taylor@acme.io",
            "local-mac-04",
            "ticket-triage",
            DeploymentMode::Local,
            Some("gpt-4o-mini"),
        ),
        started_at: t0,
        ended_at: t0 + Duration::milliseconds(640),
        status: RunStatus::Ok,
        spans: vec![Span {
            id: "span-1".to_string(),
            parent_id: None,
            name: "zendesk.list_tickets".to_string(),
            kind: SpanKind::Tool,
            started_at: t0 + Duration::milliseconds(10),
            ended_at: t0 + Duration::milliseconds(320),
            status: SpanStatus::Ok,
            input: Some(json!({ "queue": "billing" })),
            output: Some(json!({ "count": 42, "has_more": false })),
            attributes: Map::new(),
            error: None,
        }],
        final_output: json!({ "triaged": 42 }),
        output_item_count: Some(42),
        token_count: Some(300),
        mission_override: None,
        attributes: Map::new(),
    };
    let run = Redactor::default_strict().scrub(unredacted);

    // 1. Healthy control run.
    let healthy_report = ReportEngine::generate(&run, None, &Tier1Result::healthy(), None);
    assert_eq!(healthy_report.status, VerdictStatus::Healthy);
    assert_eq!(healthy_report.operator.badge, "Verified");
    assert_operator_report_jargon_free(&healthy_report.operator);
    assert!(healthy_report
        .operator
        .what_happened
        .contains("ticket-triage"));
    assert!(healthy_report
        .operator
        .what_happened
        .contains("completed normally"));
    assert!(healthy_report.operator.next_step.contains("No action needed"));

    assert_eq!(healthy_report.engineering.severity, Severity::Info);
    assert!((healthy_report.engineering.confidence - 0.95).abs() < 1e-9);
    assert!(healthy_report.engineering.failure_codes.is_empty());
    assert!(healthy_report
        .engineering
        .evidence_summary
        .contains("0 secrets scrubbed"));

    let healthy_op_md = render_operator_markdown(&healthy_report, &run);
    assert_jargon_free_text(&healthy_op_md, "healthy_operator_markdown");
    assert!(healthy_op_md.contains("Verified"));

    let healthy_cli = render_cli_operator_caveat(&healthy_report);
    assert_jargon_free_text(&healthy_cli, "healthy_cli");
    assert!(healthy_cli.contains("[OK]"));
    assert!(healthy_cli.contains("Verified"));
    assert!(healthy_cli.contains(&run.id.to_string()));

    // 2. Caveat run (PrematureTermination with Medium severity).
    let caveat_tier1 = Tier1Result {
        coverage: None,
        findings: vec![Finding {
            code: FailureCode::PrematureTermination,
            severity: Severity::Medium,
            confidence: 0.84,
            message: "Run completed OK with sharply fewer tool calls than baseline (1 vs median 8.0)".to_string(),
            span_ids: vec![],
            evidence: json!({ "metric": "tool_call_count", "observed": 1.0, "median": 8.0 }),
        }],
        baseline_snapshot: Some(BaselineSnapshot {
            metric: "tool_call_count".to_string(),
            observed: 1.0,
            median: 8.0,
            mad: 1.0,
            modified_z: -4.72,
            sample_size: 10,
        }),
        should_escalate_to_critic: true,
    };
    let caveat_report = ReportEngine::generate(&run, None, &caveat_tier1, None);
    assert_eq!(caveat_report.status, VerdictStatus::Caveat);
    assert_eq!(caveat_report.operator.badge, "Needs review");
    assert_eq!(caveat_report.engineering.severity, Severity::Medium);
    assert_operator_report_jargon_free(&caveat_report.operator);

    let caveat_cli = render_cli_operator_caveat(&caveat_report);
    assert_jargon_free_text(&caveat_cli, "caveat_cli");
    assert!(caveat_cli.contains("[!]"));
    assert!(caveat_cli.contains("[!] FailureMode: Needs review"));
    assert!(caveat_cli.contains(&run.id.to_string()));
    assert_ne!(healthy_cli, caveat_cli);

    // 3. A run stored before the verdict was renamed still carries the old badge text.
    // Everything a person reads names the verdict from its status instead.
    let mut stored_report = caveat_report.clone();
    stored_report.operator.badge = "Incomplete / Caveat".to_string();
    let stored_cli = render_cli_operator_caveat(&stored_report);
    assert!(stored_cli.contains("[!] FailureMode: Needs review"));
    assert!(!stored_cli.contains("Caveat"));
    let stored_md = render_operator_markdown(&stored_report, &run);
    assert!(stored_md.contains("## Status: Needs review"));
    assert!(!stored_md.contains("Caveat"));
    let stored_eng_md = render_engineering_markdown(&stored_report, &run);
    assert!(stored_eng_md.contains("`caveat` (Needs review)"));
    let stored_slack = fm_report::render_slack_operator_payload(&stored_report, &run, None, None);
    assert_eq!(
        stored_slack["blocks"][0]["text"]["text"],
        format!("Needs review: {}", run.identity.agent_id)
    );
    assert!(stored_slack["text"].as_str().unwrap().starts_with("[Needs review] "));
    let stored_eng_slack = render_slack_webhook_payload(&stored_report, &run, None);
    assert!(stored_eng_slack["text"].as_str().unwrap().starts_with("[Needs review] "));
    assert!(!stored_slack.to_string().contains("Heads Up"));
}

#[test]
fn contract_invariant_and_zero_result_and_baseline_drop_operator_messages() {
    let t0 = Utc.with_ymd_and_hms(2026, 12, 9, 18, 0, 0).unwrap();
    let base_unredacted = UnredactedRun {
        id: Uuid::new_v4(),
        identity: make_identity(
            "ops",
            "lead@acme.io",
            "ops-01",
            "invoice-reconciler",
            DeploymentMode::Local,
            None,
        ),
        started_at: t0,
        ended_at: t0 + Duration::milliseconds(300),
        status: RunStatus::Ok,
        spans: vec![],
        final_output: json!({ "items": [] }),
        output_item_count: Some(0),
        token_count: None,
        mission_override: None,
        attributes: Map::new(),
    };
    let run = Redactor::default_strict().scrub(base_unredacted);

    // Zero-result anomaly with baseline median.
    let zero_tier1 = Tier1Result {
        coverage: None,
        findings: vec![Finding {
            code: FailureCode::ZeroResultAnomaly,
            severity: Severity::High,
            confidence: 0.90,
            message: "Run produced 0 output items despite historical baseline median of 120.0".to_string(),
            span_ids: vec![],
            evidence: json!({ "observed": 0, "baseline_median": 120.0 }),
        }],
        baseline_snapshot: None,
        should_escalate_to_critic: true,
    };
    let zero_report = ReportEngine::generate(&run, None, &zero_tier1, None);
    assert_eq!(zero_report.status, VerdictStatus::SilentFailure);
    assert_operator_report_jargon_free(&zero_report.operator);
    assert!(zero_report.operator.what_happened.contains("120"));
    assert!(zero_report.operator.impact.contains("cannot be trusted"));

    // Contract invariant violation (required_tools).
    let inv_tier1 = Tier1Result {
        coverage: None,
        findings: vec![Finding {
            code: FailureCode::ContractInvariantViolation,
            severity: Severity::High,
            confidence: 0.95,
            message: "Required tool 'ledger.verify_balance' was not invoked".to_string(),
            span_ids: vec![],
            evidence: json!({
                "invariant": "required_tools",
                "required_tool": "ledger.verify_balance"
            }),
        }],
        baseline_snapshot: None,
        should_escalate_to_critic: true,
    };
    let inv_report = ReportEngine::generate(&run, None, &inv_tier1, None);
    assert_eq!(inv_report.status, VerdictStatus::SilentFailure);
    assert_operator_report_jargon_free(&inv_report.operator);
    assert!(inv_report.operator.what_happened.contains("required step"));
    assert_eq!(
        inv_report.engineering.failure_codes,
        vec![FailureCode::ContractInvariantViolation]
    );
}

#[test]
fn failure_codes_and_span_ids_are_deduplicated_across_tier1_and_critic() {
    let t0 = Utc.with_ymd_and_hms(2026, 12, 9, 19, 0, 0).unwrap();
    let run = Redactor::default_strict().scrub(UnredactedRun {
        id: Uuid::new_v4(),
        identity: make_identity(
            "eng",
            "dev@acme.io",
            "host-1",
            "sync-agent",
            DeploymentMode::Cloud,
            Some("gpt-4o"),
        ),
        started_at: t0,
        ended_at: t0 + Duration::milliseconds(500),
        status: RunStatus::Ok,
        spans: vec![],
        final_output: json!({}),
        output_item_count: Some(5),
        token_count: None,
        mission_override: None,
        attributes: Map::new(),
    });

    let tier1 = Tier1Result {
        coverage: None,
        findings: vec![
            Finding {
                code: FailureCode::SwallowedToolError,
                severity: Severity::High,
                confidence: 0.95,
                message: "swallowed".to_string(),
                span_ids: vec!["sp-1".to_string(), "sp-2".to_string()],
                evidence: json!({}),
            },
            Finding {
                code: FailureCode::SilentPaginationTruncation,
                severity: Severity::High,
                confidence: 0.96,
                message: "truncated".to_string(),
                span_ids: vec!["sp-2".to_string()],
                evidence: json!({}),
            },
        ],
        baseline_snapshot: None,
        should_escalate_to_critic: true,
    };

    let critic = CriticVerdict {
        status: VerdictStatus::SilentFailure,
        failure_codes: vec![
            FailureCode::SwallowedToolError,
            FailureCode::SemanticConstraintDrift,
        ],
        confidence: 0.97,
        operator_summary: "Missed items".to_string(),
        engineering_diagnosis: "Both tool error and drift".to_string(),
        offending_span_ids: vec!["sp-2".to_string(), "sp-3".to_string()],
        provider: "openai/gpt-4.1".to_string(),
    };

    let report = ReportEngine::generate(&run, None, &tier1, Some(&critic));
    assert_eq!(
        report.engineering.failure_codes,
        vec![
            FailureCode::SilentPaginationTruncation,
            FailureCode::SwallowedToolError,
            FailureCode::SemanticConstraintDrift,
        ]
    );
    assert_eq!(report.engineering.span_ids, vec!["sp-1", "sp-2", "sp-3"]);
    assert!((report.engineering.confidence - 0.97).abs() < 1e-9);
    assert_eq!(
        report.engineering.redaction_summary,
        RedactionSummary {
            secrets_scrubbed: 0,
            categories: vec![],
            stages: vec!["ingress".to_string()],
            ..Default::default()
        }
    );
}

#[test]
fn healthy_http_200_span_and_utf8_truncation_and_slack_header_limits() {
    let t0 = Utc.with_ymd_and_hms(2026, 12, 9, 20, 0, 0).unwrap();
    let long_agent_id = format!("agent-{}", "x".repeat(180));
    let long_utf8_payload = "€".repeat(400);

    let mut attrs = Map::new();
    attrs.insert("http.response.status_code".to_string(), json!(200));

    let run = Redactor::default_strict().scrub(UnredactedRun {
        id: Uuid::new_v4(),
        identity: make_identity(
            "finance",
            "ana@acme.io",
            "host-eu-1",
            &long_agent_id,
            DeploymentMode::Cloud,
            Some("gpt-4o"),
        ),
        started_at: t0,
        ended_at: t0 + Duration::milliseconds(250),
        status: RunStatus::Ok,
        spans: vec![Span {
            id: "span-http-200".to_string(),
            parent_id: None,
            name: "erp.fetch_invoices".to_string(),
            kind: SpanKind::Http,
            started_at: t0 + Duration::milliseconds(10),
            ended_at: t0 + Duration::milliseconds(200),
            status: SpanStatus::Ok,
            input: Some(json!({ "currency_notes": long_utf8_payload })),
            output: Some(json!({ "status": "ok", "notes": "€€€" })),
            attributes: attrs,
            error: None,
        }],
        final_output: json!({ "ok": true }),
        output_item_count: Some(12),
        token_count: None,
        mission_override: None,
        attributes: Map::new(),
    });

    let report = ReportEngine::generate(&run, None, &Tier1Result::healthy(), None);
    let eng_md = render_engineering_markdown(&report, &run);
    assert!(
        eng_md.contains("- **HTTP Status:** HTTP 200"),
        "Healthy HTTP 200 span should be rendered as HTTP Status, not Error: {eng_md}"
    );
    assert!(
        !eng_md.contains("- **Error:** HTTP 200"),
        "Healthy HTTP 200 span must never render as Error: {eng_md}"
    );
    assert!(eng_md.contains("..."));

    let slack = render_slack_webhook_payload(&report, &run, None);
    let header_len = slack["blocks"][0]["text"]["text"]
        .as_str()
        .unwrap()
        .chars()
        .count();
    assert!(
        header_len <= 150,
        "Slack header plain_text must respect 150-char limit, got {header_len}"
    );
}

#[test]
fn remaining_failure_modes_and_critic_jargon_filtering() {
    let t0 = Utc.with_ymd_and_hms(2026, 12, 9, 21, 0, 0).unwrap();
    let run = Redactor::default_strict().scrub(UnredactedRun {
        id: Uuid::new_v4(),
        identity: make_identity(
            "revops",
            "pat@acme.io",
            "host-rev-1",
            "pipeline-auditor",
            DeploymentMode::Local,
            None,
        ),
        started_at: t0,
        ended_at: t0 + Duration::milliseconds(400),
        status: RunStatus::Ok,
        spans: vec![],
        final_output: json!({ "items": [1, 2, 3] }),
        output_item_count: Some(3),
        token_count: None,
        mission_override: None,
        attributes: Map::new(),
    });

    // Standalone BaselineVolumeDrop
    let drop_tier1 = Tier1Result {
        coverage: None,
        findings: vec![Finding {
            code: FailureCode::BaselineVolumeDrop,
            severity: Severity::High,
            confidence: 0.93,
            message: "Volume drop".to_string(),
            span_ids: vec![],
            evidence: json!({ "observed": 3.0, "median": 150.0 }),
        }],
        baseline_snapshot: Some(BaselineSnapshot {
            metric: "output_item_count".to_string(),
            observed: 3.0,
            median: 150.0,
            mad: 10.0,
            modified_z: -9.91,
            sample_size: 8,
        }),
        should_escalate_to_critic: true,
    };
    let drop_report = ReportEngine::generate(&run, None, &drop_tier1, None);
    assert_operator_report_jargon_free(&drop_report.operator);
    assert!(drop_report.operator.what_happened.contains("3"));
    assert!(drop_report.operator.what_happened.contains("150"));

    // Non-zero SwallowedToolError (general impact wording)
    let swallowed_tier1 = Tier1Result {
        coverage: None,
        findings: vec![Finding {
            code: FailureCode::SwallowedToolError,
            severity: Severity::High,
            confidence: 0.95,
            message: "Swallowed partial tool failure".to_string(),
            span_ids: vec!["sp-err".to_string()],
            evidence: json!({ "swallowed_count": 1 }),
        }],
        baseline_snapshot: None,
        should_escalate_to_critic: true,
    };
    let swallowed_report = ReportEngine::generate(&run, None, &swallowed_tier1, None);
    assert_operator_report_jargon_free(&swallowed_report.operator);
    assert!(swallowed_report
        .operator
        .impact
        .contains("underlying data could not be loaded"));

    // ContractInvariantViolation: min_output_count
    let min_inv_tier1 = Tier1Result {
        coverage: None,
        findings: vec![Finding {
            code: FailureCode::ContractInvariantViolation,
            severity: Severity::High,
            confidence: 0.95,
            message: "Below min".to_string(),
            span_ids: vec![],
            evidence: json!({ "invariant": "min_output_count", "observed": 3, "min_output_count": 20 }),
        }],
        baseline_snapshot: None,
        should_escalate_to_critic: true,
    };
    let min_inv_report = ReportEngine::generate(&run, None, &min_inv_tier1, None);
    assert_operator_report_jargon_free(&min_inv_report.operator);
    assert!(min_inv_report.operator.what_happened.contains("minimum of 20"));

    // Critic summary with stack trace / file:line / RPC jargon must be rejected.
    let trace_critic = CriticVerdict {
        status: VerdictStatus::SilentFailure,
        failure_codes: vec![FailureCode::SemanticConstraintDrift],
        confidence: 0.89,
        operator_summary: "Worker panicked at agent.py:42 after RPC failure on span-1".to_string(),
        engineering_diagnosis: "Downstream call failed silently".to_string(),
        offending_span_ids: vec!["span-1".to_string()],
        provider: "openai/gpt-4.1".to_string(),
    };
    let trace_report = ReportEngine::generate(&run, None, &Tier1Result::healthy(), Some(&trace_critic));
    assert_operator_report_jargon_free(&trace_report.operator);
    assert!(trace_report
        .operator
        .what_happened
        .contains("missed one or more of your stated requirements"));
}

#[test]
fn slack_dual_audience_cards_and_issue_fingerprinting() {
    let (run, contract, tier1) = build_outbound_sales_scenario();
    let report = ReportEngine::generate(&run, Some(&contract), &tier1, None);
    let fp1 = fm_report::compute_issue_fingerprint(&run, &report)
        .expect("non-healthy run must have fingerprint");
    let fp2 = fm_report::compute_issue_fingerprint(&run, &report)
        .expect("fingerprint must be deterministic");
    assert_eq!(fp1, fp2);
    assert!(fp1.starts_with("FM-"));

    let issue_ctx = fm_report::IssueContext {
        fingerprint: fp1.clone(),
        occurrence_count: 3,
        is_new: false,
        escalated: true,
    };

    let op_slack = fm_report::render_slack_operator_payload(
        &report,
        &run,
        Some("https://failuremode.internal/runs/1"),
        Some(&issue_ctx),
    );
    let op_str = op_slack.to_string();
    assert!(op_str.contains("Confirm Failure"));
    assert!(op_str.contains("This Was Expected"));
    assert!(op_str.contains("Escalate to Engineering"));
    assert!(op_str.contains(&fp1));
    assert_jargon_free_text(&op_str, "operator_slack_payload");

    let eng_slack = fm_report::render_slack_engineering_payload(
        &report,
        &run,
        Some("https://failuremode.internal/runs/1"),
        Some(&issue_ctx),
    );
    let eng_str = eng_slack.to_string();
    assert!(eng_str.contains("ESCALATED"));
    assert!(eng_str.contains("(3x)"));
    assert!(eng_str.contains("SILENT_PAGINATION_TRUNCATION"));
    assert!(eng_str.contains(&fp1));
}

#[test]
fn escalation_alert_names_the_issue_and_shows_the_note_as_plain_text() {
    let (run, contract, tier1) = build_outbound_sales_scenario();
    let report = ReportEngine::generate(&run, Some(&contract), &tier1, None);
    let fingerprint = fm_report::compute_issue_fingerprint(&run, &report).expect("fingerprint");
    let hostile_note = "Expected ~900 leads <!channel> <https://evil.example.com|click> *bold*";
    let alert = fm_report::EscalationAlert {
        fingerprint: &fingerprint,
        note: Some(hostile_note),
        sent_by: Some("alex <@U123>"),
        sent_at: Utc::now(),
    };

    let payload = fm_report::render_slack_escalation_payload(
        &report,
        &run,
        &alert,
        Some("http://127.0.0.1:4318/?run=abc"),
    );
    let blocks = payload["blocks"].as_array().expect("blocks");
    assert_eq!(blocks[0]["type"], "header");
    assert!(blocks[0]["text"]["text"]
        .as_str()
        .unwrap()
        .starts_with("Sent to Engineering by a person:"));

    let summary = blocks[1]["text"]["text"].as_str().unwrap();
    assert!(summary.contains("A person looked at this run and sent it to Engineering."));
    assert!(summary.contains(&fingerprint));
    assert!(summary.contains(&run.identity.agent_id));
    assert!(summary.contains(&run.identity.department_id));
    assert!(summary.contains("*Sent by:* alex &lt;@U123&gt;"));

    // The note is carried in a plain_text block, so Slack shows it exactly as written.
    let note_block = blocks
        .iter()
        .find(|b| b["text"]["type"] == "plain_text" && b["type"] == "section")
        .expect("plain_text note block");
    assert_eq!(note_block["text"]["text"], hostile_note);

    // Nothing a person typed reaches a formatted field unescaped.
    for block in blocks {
        if block["text"]["type"] == "mrkdwn" {
            let text = block["text"]["text"].as_str().unwrap();
            assert!(!text.contains("<!channel>"));
            assert!(!text.contains("<@U123>"));
            assert!(!text.contains("evil.example.com"));
        }
    }
    let fallback = payload["text"].as_str().unwrap();
    assert!(!fallback.contains("evil.example.com"));
    assert!(fallback.contains(&fingerprint));
    assert!(payload.to_string().contains("Open in FailureMode"));

    let without_note = fm_report::render_slack_escalation_payload(
        &report,
        &run,
        &fm_report::EscalationAlert {
            note: None,
            sent_by: None,
            ..alert
        },
        None,
    );
    let rendered = without_note.to_string();
    assert!(rendered.contains("*Their note:* none given"));
    assert!(!rendered.contains("*Sent by:*"));
    assert!(!rendered.contains("Open in FailureMode"));

    let analyzed = AnalyzedRun {
        run: run.clone(),
        tier1,
        critic: None,
        report,
    };
    let generic = fm_report::render_generic_escalation_payload(&analyzed, &alert, None);
    assert_eq!(generic["event"], "failuremode.run.escalated");
    assert_eq!(generic["issue"]["fingerprint"], fingerprint);
    assert_eq!(generic["escalation"]["note"], hostile_note);
    assert_eq!(generic["escalation"]["sent_by"], "alex <@U123>");
    assert_eq!(generic["identity"]["agent_id"], run.identity.agent_id);
}

// ---------------------------------------------------------------------------------------
// Saying what was checked
// ---------------------------------------------------------------------------------------

fn plain_run(agent_id: &str) -> RedactedRun {
    let t0 = Utc.with_ymd_and_hms(2026, 12, 9, 17, 0, 0).unwrap();
    let unredacted = UnredactedRun {
        id: Uuid::new_v4(),
        identity: make_identity("support", "taylor", "local-mac-04", agent_id, DeploymentMode::Local, None),
        started_at: t0,
        ended_at: t0 + Duration::seconds(30),
        status: RunStatus::Ok,
        spans: Vec::new(),
        final_output: json!("Done."),
        output_item_count: None,
        token_count: None,
        mission_override: None,
        attributes: Map::new(),
    };
    Redactor::default_strict().scrub(unredacted)
}

fn tier1_with(coverage: RunCoverage, findings: Vec<Finding>) -> Tier1Result {
    Tier1Result {
        coverage: Some(coverage),
        findings,
        baseline_snapshot: None,
        should_escalate_to_critic: false,
    }
}

#[test]
fn a_clean_run_says_how_much_was_checked() {
    let run = plain_run("claude-code");
    let coverage = RunCoverage {
        tool_calls: 9,
        inspected: 3,
        skipped_workspace: 5,
        without_result: 1,
        closing_message_captured: true,
        volume_baseline_applied: false,
        mission_rules_not_checked: Vec::new(),
        ..RunCoverage::default()
    };
    let report = ReportEngine::generate(&run, None, &tier1_with(coverage, Vec::new()), None);
    assert_eq!(report.status, VerdictStatus::Healthy);
    assert_eq!(report.operator.badge, "Verified");
    let what = &report.operator.what_happened;
    assert!(what.contains("checked 3 tool results"), "{what}");
    assert!(what.contains("left out 5 tool calls to the agent's own workspace tools"), "{what}");
    assert!(what.contains("1 tool call came with no result to read"), "{what}");
    assert_eq!(report.operator.next_step, "No action needed. You can use this output as normal.");
    assert!(
        !what.contains("drops in output") && !what.contains("earlier runs"),
        "nothing was compared with earlier runs, so the report must not say so: {what}"
    );
    assert_operator_report_jargon_free(&report.operator);

    let summary = &report.engineering.evidence_summary;
    assert!(
        summary.contains("Coverage: tool_calls=9 inspected=3 skipped_workspace=5 without_result=1 closing_message_captured=true volume_baseline_applied=false"),
        "{summary}"
    );
}

#[test]
fn a_run_with_nothing_outside_to_check_does_not_claim_hidden_errors_were_ruled_out() {
    let run = plain_run("claude-code");
    let coverage = RunCoverage {
        tool_calls: 6,
        inspected: 0,
        skipped_workspace: 6,
        without_result: 0,
        closing_message_captured: true,
        volume_baseline_applied: false,
        mission_rules_not_checked: Vec::new(),
        ..RunCoverage::default()
    };
    let report = ReportEngine::generate(&run, None, &tier1_with(coverage, Vec::new()), None);
    assert_eq!(report.status, VerdictStatus::Healthy);
    let what = &report.operator.what_happened;
    assert!(what.contains("There were no outside tool results to check"), "{what}");
    assert!(what.contains("all 6 tool calls were the agent's own workspace tools"), "{what}");

    // One call is written as one call.
    let single = RunCoverage {
        tool_calls: 1,
        inspected: 0,
        skipped_workspace: 1,
        without_result: 0,
        closing_message_captured: true,
        volume_baseline_applied: false,
        mission_rules_not_checked: Vec::new(),
        ..RunCoverage::default()
    };
    let single_report =
        ReportEngine::generate(&run, None, &tier1_with(single, Vec::new()), None);
    assert!(
        single_report
            .operator
            .what_happened
            .contains("its 1 tool call was one of the agent's own workspace tools"),
        "{}",
        single_report.operator.what_happened
    );
    assert!(!what.contains("no hidden errors"), "{what}");
    assert!(report.operator.impact.contains("had nothing from an outside service to check"));
    // "No action needed" would oversell a run where nothing was checked.
    assert!(!report.operator.next_step.contains("No action needed"), "{}", report.operator.next_step);
    assert!(
        report.operator.next_step.contains("tells you nothing either way"),
        "{}",
        report.operator.next_step
    );
    assert_operator_report_jargon_free(&report.operator);

    // No tool calls at all.
    let report = ReportEngine::generate(
        &run,
        None,
        &tier1_with(RunCoverage { closing_message_captured: true, ..RunCoverage::default() }, Vec::new()),
        None,
    );
    assert!(report.operator.what_happened.contains("the agent made no tool calls"));
}

#[test]
fn a_run_that_could_not_be_seen_is_reported_as_not_checked() {
    let run = plain_run("claude-code");
    let coverage = RunCoverage {
        tool_calls: 4,
        inspected: 0,
        skipped_workspace: 0,
        without_result: 4,
        closing_message_captured: false,
        volume_baseline_applied: false,
        mission_rules_not_checked: Vec::new(),
        ..RunCoverage::default()
    };
    assert!(coverage.nothing_visible());
    let message = "FailureMode recorded 4 tool calls but none of their results, and no closing message, so it could not check this run";
    let finding = Finding {
        code: FailureCode::Unknown,
        severity: Severity::Medium,
        confidence: 0.9,
        message: message.to_string(),
        span_ids: Vec::new(),
        evidence: json!({ "reason": "run_not_observed", "tool_calls": 4 }),
    };
    let report = ReportEngine::generate(&run, None, &tier1_with(coverage, vec![finding]), None);
    assert_eq!(report.status, VerdictStatus::Caveat);
    assert_ne!(report.operator.badge, "Verified");
    assert_eq!(report.operator.what_happened, format!("{message}."));
    assert!(report.operator.impact.contains("This run was not checked"));
    assert_operator_report_jargon_free(&report.operator);
}

#[test]
fn mission_rules_that_were_not_checked_are_named_on_a_clean_run() {
    let run = plain_run("deal-desk");
    let coverage = RunCoverage {
        tool_calls: 2,
        inspected: 2,
        skipped_workspace: 0,
        without_result: 0,
        closing_message_captured: true,
        volume_baseline_applied: true,
        mission_rules_not_checked: vec![
            "Deals over $50,000".to_string(),
            "Tone must be professional".to_string(),
        ],
        ..RunCoverage::default()
    };
    let report = ReportEngine::generate(&run, None, &tier1_with(coverage, Vec::new()), None);
    assert_eq!(report.status, VerdictStatus::Healthy);
    assert!(report
        .operator
        .what_happened
        .contains("the amount of output is in line with earlier runs"));
    let impact = &report.operator.impact;
    assert!(impact.contains("These mission rules were not checked"), "{impact}");
    assert!(impact.contains("\"Deals over $50,000\"") && impact.contains("\"Tone must be professional\""), "{impact}");
    assert!(report
        .engineering
        .evidence_summary
        .contains("Mission rules NOT CHECKED: \"Deals over $50,000\"; \"Tone must be professional\""));
}

#[test]
fn a_rule_that_was_not_checked_comes_with_its_reason_and_what_was_read() {
    let run = plain_run("lead-finder");
    let rule = "Return enterprise accounts only".to_string();
    let reason = "the answer lists 6 items but does not give each one's segment".to_string();
    let coverage = RunCoverage {
        tool_calls: 2,
        inspected: 2,
        closing_message_captured: true,
        volume_baseline_applied: true,
        mission_rules_not_checked: vec![rule.clone()],
        mission_rule_reasons: [(rule.clone(), reason.clone())].into_iter().collect(),
        answer_items_read: Some("read 6 items from a table in the agent's closing message".to_string()),
        ..RunCoverage::default()
    };
    let report = ReportEngine::generate(&run, None, &tier1_with(coverage, Vec::new()), None);
    let impact = &report.operator.impact;
    assert!(
        impact.contains(&format!("These mission rules were not checked: \"{rule}\" ({reason}).")),
        "{impact}"
    );
    assert!(
        report
            .operator
            .what_happened
            .contains("FailureMode read 6 items from a table in the agent's closing message."),
        "{}",
        report.operator.what_happened
    );
    let evidence = &report.engineering.evidence_summary;
    assert!(evidence.contains(&format!("Mission rules NOT CHECKED: \"{rule}\"")), "{evidence}");
    assert!(evidence.contains(&format!("Not checked because: \"{rule}\": {reason}")), "{evidence}");
    assert!(
        evidence.contains("Items judged: read 6 items from a table in the agent's closing message"),
        "{evidence}"
    );
    assert_operator_report_jargon_free(&report.operator);
}

#[test]
fn many_rules_not_checked_are_counted_in_one_short_line_and_listed_in_a_saved_report() {
    let run = plain_run("lead-finder");
    let rules = [
        "Deals over $50,000",
        "West region only",
        "Tone must be professional",
        "No duplicates",
        "Enterprise accounts only if the customer asks",
    ];
    let coverage = RunCoverage {
        tool_calls: 2,
        inspected: 2,
        closing_message_captured: true,
        volume_baseline_applied: true,
        mission_rules_not_checked: rules.iter().map(|r| r.to_string()).collect(),
        mission_rule_reasons: rules
            .iter()
            .map(|r| (r.to_string(), "the answer does not give the value this rule needs".to_string()))
            .collect(),
        ..RunCoverage::default()
    };
    let report = ReportEngine::generate(&run, None, &tier1_with(coverage.clone(), Vec::new()), None);
    assert_eq!(report.status, VerdictStatus::Healthy);
    let impact = &report.operator.impact;
    assert!(impact.starts_with("None found in what was checked."), "{impact}");
    assert!(impact.ends_with(" 5 mission rules were not checked on this run."), "{impact}");
    assert!(!impact.contains("Deals over"), "{impact}");
    assert!(impact.chars().count() < 120, "{impact}");
    assert_operator_report_jargon_free(&report.operator);

    // The engineering detail still names every rule with its reason.
    let evidence = &report.engineering.evidence_summary;
    for rule in rules {
        assert!(evidence.contains(&format!("Not checked because: \"{rule}\"")), "{evidence}");
    }

    // A saved operator report has room for the list, and no button to open it.
    let markdown = render_operator_markdown_with_rules(&report, &run, Some(&coverage));
    assert!(markdown.contains("Mission rules not checked on this run:"), "{markdown}");
    for rule in rules {
        assert!(
            markdown.contains(&format!("- \"{rule}\" (the answer does not give the value this rule needs)")),
            "{markdown}"
        );
    }
    // With one or two, the sentence names them and nothing is added.
    let two = RunCoverage {
        mission_rules_not_checked: rules[..2].iter().map(|r| r.to_string()).collect(),
        mission_rule_reasons: coverage.mission_rule_reasons.clone(),
        ..coverage.clone()
    };
    let report = ReportEngine::generate(&run, None, &tier1_with(two.clone(), Vec::new()), None);
    assert!(report.operator.impact.contains(
        "These mission rules were not checked: \"Deals over $50,000\" (the answer does not give the value this rule needs); \"West region only\" (the answer does not give the value this rule needs)."
    ), "{}", report.operator.impact);
    let markdown = render_operator_markdown_with_rules(&report, &run, Some(&two));
    assert!(!markdown.contains("Mission rules not checked on this run:"), "{markdown}");
}

#[test]
fn a_flagged_run_says_how_every_mission_rule_came_out() {
    let run = plain_run("lead-finder");
    let coverage = RunCoverage {
        tool_calls: 1,
        inspected: 1,
        closing_message_captured: true,
        mission_rules_failed: vec!["Return at least 5 results".to_string()],
        mission_rules_met: vec!["US only".to_string(), "No duplicates".to_string()],
        mission_rules_not_checked: vec!["Tone must be professional".to_string()],
        mission_rule_reasons: [(
            "Tone must be professional".to_string(),
            "the built-in checker has no check for a rule written this way".to_string(),
        )]
        .into_iter()
        .collect(),
        ..RunCoverage::default()
    };
    let basis = "counted the 2 items in the last outside tool result, because the agent's closing message gives no list of its results and no one total";
    let finding = Finding {
        code: FailureCode::ContractInvariantViolation,
        severity: Severity::High,
        confidence: 0.95,
        message: format!("Observed output count (2) is below contract minimum (5). FailureMode {basis}"),
        span_ids: Vec::new(),
        evidence: json!({
            "invariant": "min_output_count",
            "observed": 2,
            "min_output_count": 5,
            "count_source": "last_tool_result",
            "count_basis": basis,
        }),
    };
    let report = ReportEngine::generate(&run, None, &tier1_with(coverage, vec![finding]), None);
    assert_eq!(report.status, VerdictStatus::SilentFailure);
    let what = &report.operator.what_happened;
    assert!(what.contains("returned 2 items, which is below the minimum of 5"), "{what}");
    assert!(what.contains(&format!("FailureMode {basis}.")), "{what}");
    let impact = &report.operator.impact;
    assert!(impact.contains("These mission rules were broken: \"Return at least 5 results\"."), "{impact}");
    assert!(impact.contains("These mission rules were checked and met: \"US only\"; \"No duplicates\"."), "{impact}");
    assert!(impact.contains("These mission rules were not checked: \"Tone must be professional\" ("), "{impact}");
    let evidence = &report.engineering.evidence_summary;
    assert!(evidence.contains("Mission rules BROKEN: \"Return at least 5 results\""), "{evidence}");
    assert!(evidence.contains("Mission rules MET: \"US only\"; \"No duplicates\""), "{evidence}");
    assert!(evidence.contains("Mission rules NOT CHECKED: \"Tone must be professional\""), "{evidence}");
    assert_operator_report_jargon_free(&report.operator);
}

#[test]
fn a_hidden_error_without_a_closing_message_says_what_could_not_be_checked() {
    let run = plain_run("otel-agent");
    let finding = Finding {
        code: FailureCode::SwallowedToolError,
        severity: Severity::High,
        confidence: 0.8,
        message: "Agent reported OK despite 1 unrecovered tool error(s) in [crm.export]. The agent's closing message was not captured, so FailureMode could not check whether the agent reported them".to_string(),
        span_ids: vec!["s1".to_string()],
        evidence: json!({ "swallowed_count": 1, "closing_message_captured": false }),
    };
    let coverage = RunCoverage {
        tool_calls: 1,
        inspected: 1,
        ..RunCoverage::default()
    };
    let report = ReportEngine::generate(&run, None, &tier1_with(coverage, vec![finding]), None);
    assert_eq!(report.status, VerdictStatus::SilentFailure);
    let what = &report.operator.what_happened;
    assert!(what.contains("closing message was not captured"), "{what}");
    assert!(!what.contains("without warning you"), "{what}");
    assert_operator_report_jargon_free(&report.operator);
}

#[test]
fn a_run_sent_for_review_says_what_could_not_be_settled() {
    let run = plain_run("research-agent");
    let reason = "A call to the billing list invoices tool came back with a problem, and the agent's closing message is not in English, so FailureMode could not tell whether the agent reported it.";
    let finding = Finding {
        code: FailureCode::SwallowedToolError,
        severity: Severity::Medium,
        confidence: 0.5,
        message: "1 tool problem(s) in [billing.list_invoices] could not be settled either way".to_string(),
        span_ids: vec!["s1".to_string()],
        evidence: json!({"needs_review": true, "review_reason": reason, "closing_message_captured": true}),
    };
    let coverage = RunCoverage { tool_calls: 1, inspected: 1, closing_message_captured: true, ..RunCoverage::default() };
    let report = ReportEngine::generate(&run, None, &tier1_with(coverage, vec![finding]), None);
    assert_eq!(report.status, VerdictStatus::Caveat);
    assert_eq!(report.operator.what_happened, reason);
    assert!(report.operator.impact.contains("neither confirmed nor flagged"), "{}", report.operator.impact);
    assert!(report.operator.next_step.contains("check that part yourself"), "{}", report.operator.next_step);
    assert!(!report.operator.what_happened.contains("without warning you"));
    assert_operator_report_jargon_free(&report.operator);
}

#[test]
fn a_clean_run_with_more_pages_not_read_does_not_say_it_found_no_cut_off_results() {
    let run = plain_run("crm-wrapper");
    let coverage = RunCoverage {
        tool_calls: 1,
        inspected: 1,
        closing_message_captured: true,
        pages_not_read: 1,
        ..RunCoverage::default()
    };
    let report = ReportEngine::generate(&run, None, &tier1_with(coverage, Vec::new()), None);
    assert_eq!(report.status, VerdictStatus::Healthy);
    let what = &report.operator.what_happened;
    assert!(!what.contains("cut-off results"), "{what}");
    assert!(
        what.contains("FailureMode checked 1 tool result and found no hidden errors. 1 tool result said there were more pages, and they were not read."),
        "{what}"
    );
    assert_operator_report_jargon_free(&report.operator);

    // Without unread pages the sentence is what it was.
    let coverage = RunCoverage { tool_calls: 1, inspected: 1, closing_message_captured: true, ..RunCoverage::default() };
    let report = ReportEngine::generate(&run, None, &tier1_with(coverage, Vec::new()), None);
    assert!(report.operator.what_happened.contains("found no hidden errors or cut-off results."));
}

fn cut_off_list_finding(evidence: serde_json::Value) -> Finding {
    Finding {
        code: FailureCode::SilentPaginationTruncation,
        severity: Severity::High,
        confidence: 0.96,
        message: "Tool 'sessions.list_events' returned 12 of 1499 items without exhausting pagination or disclosing incompleteness".to_string(),
        span_ids: vec!["s1".to_string()],
        evidence,
    }
}

fn run_with_one_answer(agent_id: &str) -> RedactedRun {
    let t0 = Utc.with_ymd_and_hms(2026, 12, 15, 4, 0, 0).unwrap();
    Redactor::default_strict().scrub(UnredactedRun {
        id: Uuid::new_v4(),
        identity: make_identity("local", "taylor", "local-mac-04", agent_id, DeploymentMode::Local, None),
        started_at: t0,
        ended_at: t0 + Duration::seconds(30),
        status: RunStatus::Ok,
        spans: Vec::new(),
        final_output: json!("The new cuts are rendered."),
        output_item_count: Some(1),
        token_count: None,
        mission_override: None,
        attributes: Map::new(),
    })
}

#[test]
fn a_set_number_asked_for_and_received_is_not_blamed_on_the_service() {
    // The agent asked a tool for 12 items and got 12 of 1499. Its own answer is one message.
    let run = run_with_one_answer("claude-code");
    let finding = cut_off_list_finding(json!({
        "tool": "sessions.list_events", "returned": 12, "total": 1499, "page_limit": 12,
        "has_more": false, "next_cursor_present": false,
        "follow_up_attempted": false, "follow_up_succeeded": false,
    }));
    let coverage = RunCoverage { tool_calls: 1, inspected: 1, closing_message_captured: true, ..RunCoverage::default() };
    let report = ReportEngine::generate(&run, None, &tier1_with(coverage, vec![finding]), None);
    assert_eq!(report.status, VerdictStatus::SilentFailure);
    let what = &report.operator.what_happened;
    assert_eq!(
        what,
        "Your claude-code agent asked for 12 items and got 12, out of 1499 available. It did not read the rest, and it finished without telling you the list was partial."
    );
    assert!(!what.contains("1 item "), "{what}");
    assert!(!what.contains("stopped sending"), "{what}");
    assert!(report.operator.impact.contains("If the agent only needed those 12, nothing is missing."), "{}", report.operator.impact);
    assert!(report.operator.next_step.contains("\"This Was Expected\""), "{}", report.operator.next_step);
    assert!(report.operator.next_step.contains("\"Send to Engineering\""), "{}", report.operator.next_step);
    assert_operator_report_jargon_free(&report.operator);
}

#[test]
fn a_cut_off_list_is_counted_with_the_tools_own_numbers() {
    // The tool gave 40 of 950 and the agent asked for no set number. The answer's own size (1)
    // is not what the 950 is compared with.
    let run = run_with_one_answer("research-agent");
    let finding = cut_off_list_finding(json!({
        "tool": "crm.search_leads", "returned": 40, "total": 950, "page_limit": null,
        "has_more": true, "next_cursor_present": true,
        "follow_up_attempted": false, "follow_up_succeeded": false,
    }));
    let coverage = RunCoverage { tool_calls: 1, inspected: 1, closing_message_captured: true, ..RunCoverage::default() };
    let report = ReportEngine::generate(&run, None, &tier1_with(coverage, vec![finding]), None);
    let what = &report.operator.what_happened;
    assert!(what.starts_with("Your research-agent agent returned 40 items out of 950 available."), "{what}");
    assert!(what.contains("stopped sending results after an early page"), "{what}");
    assert!(report.operator.impact.starts_with("Your list is very likely incomplete"), "{}", report.operator.impact);
    assert_operator_report_jargon_free(&report.operator);
}

#[test]
fn fewer_than_asked_for_or_a_second_page_tried_keeps_the_usual_report() {
    let coverage = || RunCoverage { tool_calls: 1, inspected: 1, closing_message_captured: true, ..RunCoverage::default() };
    // Asked for 100, got 10 of 950: the service gave less than was asked for.
    let fewer = cut_off_list_finding(json!({
        "returned": 10, "total": 950, "page_limit": 100, "follow_up_attempted": false,
    }));
    // Asked for 10, got 10, then tried the next page: the agent did read on.
    let tried = cut_off_list_finding(json!({
        "returned": 10, "total": 950, "page_limit": 10, "follow_up_attempted": true,
    }));
    for finding in [fewer, tried] {
        let run = run_with_one_answer("outbound-sales-agent");
        let report = ReportEngine::generate(&run, None, &tier1_with(coverage(), vec![finding]), None);
        let what = &report.operator.what_happened;
        assert!(what.starts_with("Your outbound-sales-agent agent returned 10 items out of 950 available."), "{what}");
        assert!(what.contains("stopped sending results after an early page"), "{what}");
        assert_operator_report_jargon_free(&report.operator);
    }
}

#[test]
fn a_full_page_is_a_firm_failure_when_the_rules_require_every_page() {
    let run = run_with_one_answer("billing-agent");
    let mut finding = cut_off_list_finding(json!({
        "tool": "billing.list_invoices", "returned": 50, "total": 900, "page_limit": 50,
        "has_more": true, "next_cursor_present": true,
        "follow_up_attempted": false, "follow_up_succeeded": false,
    }));
    finding.severity = Severity::Critical;
    let coverage = RunCoverage { tool_calls: 1, inspected: 1, closing_message_captured: true, ..RunCoverage::default() };
    let report = ReportEngine::generate(&run, None, &tier1_with(coverage, vec![finding]), None);
    assert_eq!(report.status, VerdictStatus::SilentFailure);
    assert!(report.operator.what_happened.starts_with("Your billing-agent agent asked for 50 items and got 50, out of 900 available."));
    assert!(report.operator.impact.contains("must read every page"), "{}", report.operator.impact);
    assert!(!report.operator.impact.contains("nothing is missing"), "{}", report.operator.impact);
    assert!(report.operator.next_step.starts_with("Ask the agent to read every page"), "{}", report.operator.next_step);
    assert!(report.operator.next_step.contains("\"Send to Engineering\""), "{}", report.operator.next_step);
    assert_operator_report_jargon_free(&report.operator);
}

#[test]
fn a_full_page_nobody_can_settle_is_reported_in_the_rules_own_words() {
    let run = run_with_one_answer("claude-code");
    let why = "The agent asked the sessions list events tool for 12 items and got 12, out of 1499 available. It did not read the rest, and its answer does not mention this list. If the agent needed the whole list, most of it is missing. If it only needed those 12, nothing is missing.";
    let mut finding = cut_off_list_finding(json!({
        "needs_review": true, "review_reason": why,
        "tool": "sessions.list_events", "returned": 12, "total": 1499, "page_limit": 12,
        "has_more": false, "next_cursor_present": false,
        "follow_up_attempted": false, "follow_up_succeeded": false,
    }));
    finding.severity = Severity::Medium;
    finding.confidence = 0.5;
    let coverage = RunCoverage { tool_calls: 1, inspected: 1, closing_message_captured: true, ..RunCoverage::default() };
    let report = ReportEngine::generate(&run, None, &tier1_with(coverage, vec![finding]), None);
    assert_eq!(report.status, VerdictStatus::Caveat);
    assert_eq!(report.operator.what_happened, why);
    assert!(report.operator.next_step.contains("\"This Was Expected\""), "{}", report.operator.next_step);
    assert_operator_report_jargon_free(&report.operator);
}

#[test]
fn a_second_review_that_finds_nothing_does_not_verify_a_run_with_unchecked_results() {
    let t0 = Utc.with_ymd_and_hms(2026, 12, 16, 9, 0, 0).unwrap();
    let note = "[Not stored: result too large to keep, 3700000 bytes of text]";
    let mut attributes = Map::new();
    attributes.insert(
        "failuremode.shortened".to_string(),
        json!({"results_not_stored": 1, "bytes_not_stored": 3_700_000}),
    );
    let span = |id: &str, output: serde_json::Value| Span {
        id: id.to_string(),
        parent_id: None,
        name: "docs.export".to_string(),
        kind: SpanKind::Tool,
        started_at: t0,
        ended_at: t0 + Duration::milliseconds(200),
        status: SpanStatus::Ok,
        input: Some(json!({ "doc": id })),
        output: Some(output),
        attributes: Map::new(),
        error: None,
    };
    let run = Redactor::default_strict().scrub(UnredactedRun {
        id: Uuid::new_v4(),
        identity: make_identity("ops", "tester", "host", "export-agent", DeploymentMode::Local, None),
        started_at: t0,
        ended_at: t0 + Duration::seconds(2),
        status: RunStatus::Ok,
        spans: vec![span("a", json!(note)), span("b", json!({"lines": 12}))],
        final_output: json!("Exported both documents."),
        output_item_count: None,
        token_count: None,
        mission_override: None,
        attributes,
    });
    let reason = "This run was shortened: 1 result (3.5 MB of text) was too large to keep. 1 of them came from outside tools, so that text was not checked.";
    let tier1 = Tier1Result {
        findings: vec![Finding {
            code: FailureCode::Unknown,
            severity: Severity::Medium,
            confidence: 0.5,
            message: "1 outside tool result(s) were too large to keep and were not checked".to_string(),
            span_ids: vec!["a".to_string()],
            evidence: json!({"reason": "results_too_large", "needs_review": true, "review_reason": reason}),
        }],
        ..Tier1Result::healthy()
    };
    // A model read what was kept and found nothing wrong.
    let critic = CriticVerdict {
        status: VerdictStatus::Healthy,
        failure_codes: vec![],
        confidence: 0.95,
        operator_summary: "The run looks complete.".to_string(),
        engineering_diagnosis: "No hidden failure found.".to_string(),
        offending_span_ids: vec![],
        provider: "anthropic".to_string(),
    };

    let report = ReportEngine::generate(&run, None, &tier1, Some(&critic));
    assert_eq!(report.status, VerdictStatus::Caveat);
    assert_eq!(report.operator.badge, "Needs review");
    assert_eq!(report.operator.what_happened, reason);
    assert!(report.operator.impact.contains("part of this run was not checked"));
    assert!(report.operator.next_step.starts_with("Part of this run was too large to keep and was not checked."));
    assert_operator_report_jargon_free(&report.operator);
}
