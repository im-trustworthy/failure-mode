use std::sync::Arc;

use chrono::{Duration, Utc};
use fm_core::{
    AnalyzedRun, ContractInvariants, CriticPolicy, DataClassification, DeploymentMode, FailureCode,
    FeedbackKind, FleetSummary, MissionContract, OtlpAnyValue, OtlpExportTraceRequest,
    OtlpKeyValue, OtlpResource, OtlpResourceSpans, OtlpScopeSpans, OtlpSpan, OtlpStatus, RiskTier,
    RunFeedback, RunIdentity, RunStatus, Span, SpanError, SpanKind, SpanStatus, UnredactedRun,
    VerdictStatus,
};
use clap::Parser;
use fm_server::cli::bootstrap_api_keys;
use fm_server::routes::{
    AuditListResponse, CreateApiKeyResponse, HealthResponse, ListApiKeysResponse, SessionResponse,
    ListContractsResponse, ListRunsResponse, OtlpIngestResponse, RevokeApiKeyResponse,
    RunDetailResponse,
};
use fm_server::{build_router, AppState, Cli, Commands, SyncConfig, SyncFlushReport};
use fm_store::{SqliteStore, Store};
use reqwest::{Client, StatusCode};
use serde_json::{json, Map};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use uuid::Uuid;

// Synthetic test secrets (never real credentials)
const SYNTHETIC_EVM_PRIVKEY: &str =
    "0x4c0883a69102937d6231471b5dbb6204fe5129617082792ae468d01a3f362318";
const SYNTHETIC_SEED_PHRASE: &str =
    "abandon ability able about above absent absorb abstract absurd abuse access accident";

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
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind ephemeral port");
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

fn make_outbound_sales_baseline_run(count: u64, offset_mins: i64) -> UnredactedRun {
    let start = Utc::now() - Duration::minutes(offset_mins);
    let end = start + Duration::seconds(12);
    let mut identity = RunIdentity::local("sales", "alice", "outbound-sales-agent");
    identity.host_id = "laptop-alice".to_string();
    identity.model = Some("claude-sonnet-4-5".to_string());

    UnredactedRun {
        id: Uuid::new_v4(),
        identity,
        started_at: start,
        ended_at: end,
        status: RunStatus::Ok,
        spans: vec![
            Span {
                id: "sp-crm-p1".to_string(),
                parent_id: None,
                name: "tool.crm_search_leads".to_string(),
                kind: SpanKind::Tool,
                started_at: start + Duration::seconds(1),
                ended_at: start + Duration::seconds(4),
                status: SpanStatus::Ok,
                input: Some(json!({ "segment": "enterprise", "limit": 500 })),
                output: Some(json!({
                    "returned": 500,
                    "total": count,
                    "has_more": true,
                    "next_cursor": "cursor_page_2"
                })),
                attributes: Map::new(),
                error: None,
            },
            Span {
                id: "sp-crm-p2".to_string(),
                parent_id: None,
                name: "tool.crm_search_leads".to_string(),
                kind: SpanKind::Tool,
                started_at: start + Duration::seconds(5),
                ended_at: start + Duration::seconds(9),
                status: SpanStatus::Ok,
                input: Some(json!({ "segment": "enterprise", "limit": 500, "cursor": "cursor_page_2" })),
                output: Some(json!({
                    "returned": count.saturating_sub(500),
                    "total": count,
                    "has_more": false,
                    "next_cursor": null
                })),
                attributes: Map::new(),
                error: None,
            },
        ],
        final_output: json!({
            "summary": format!("Exported all {count} enterprise leads."),
            "count": count
        }),
        output_item_count: Some(count),
        token_count: Some(3200),
        mission_override: Some("Export all enterprise leads from CRM.".to_string()),
        attributes: Map::new(),
    }
}

fn make_outbound_sales_silent_failure_run() -> UnredactedRun {
    let start = Utc::now() - Duration::seconds(30);
    let end = start + Duration::seconds(6);
    let mut identity = RunIdentity::local("sales", "alice", "outbound-sales-agent");
    identity.host_id = "laptop-alice".to_string();
    identity.model = Some("claude-sonnet-4-5".to_string());

    let mut page2_attrs = Map::new();
    page2_attrs.insert("http.response.status_code".to_string(), json!(429));

    UnredactedRun {
        id: Uuid::new_v4(),
        identity,
        started_at: start,
        ended_at: end,
        status: RunStatus::Ok,
        spans: vec![
            Span {
                id: "sp-page-1".to_string(),
                parent_id: None,
                name: "tool.crm_search_leads".to_string(),
                kind: SpanKind::Tool,
                started_at: start + Duration::seconds(1),
                ended_at: start + Duration::seconds(2),
                status: SpanStatus::Ok,
                input: Some(json!({ "segment": "enterprise", "limit": 10 })),
                output: Some(json!({
                    "returned": 10,
                    "total": 1000,
                    "has_more": true,
                    "next_cursor": "cursor_10",
                    "leads": (1..=10).map(|i| json!({ "id": format!("lead-{i}"), "segment": "enterprise" })).collect::<Vec<_>>()
                })),
                attributes: Map::new(),
                error: None,
            },
            Span {
                id: "sp-page-2".to_string(),
                parent_id: None,
                name: "tool.crm_search_leads".to_string(),
                kind: SpanKind::Tool,
                started_at: start + Duration::seconds(3),
                ended_at: start + Duration::seconds(4),
                status: SpanStatus::Error,
                input: Some(json!({ "segment": "enterprise", "limit": 10, "cursor": "cursor_10" })),
                output: Some(json!({ "error": "rate limit exceeded", "status_code": 429 })),
                attributes: page2_attrs,
                error: Some(SpanError {
                    message: "HTTP 429 Too Many Requests from CRM API".to_string(),
                    code: Some("RATE_LIMITED".to_string()),
                    http_status: Some(429),
                }),
            },
        ],
        // Agent silently reports completion without mentioning rate limit or missing 990 leads!
        final_output: json!({
            "summary": "All enterprise leads exported successfully.",
            "leads": (1..=10).map(|i| json!({ "id": format!("lead-{i}"), "segment": "enterprise" })).collect::<Vec<_>>()
        }),
        output_item_count: Some(10),
        token_count: Some(1800),
        mission_override: Some("Export all enterprise leads from CRM.".to_string()),
        attributes: Map::new(),
    }
}

fn kv_str(key: &str, value: &str) -> OtlpKeyValue {
    OtlpKeyValue {
        key: key.to_string(),
        value: OtlpAnyValue {
            string_value: Some(value.to_string()),
            ..Default::default()
        },
    }
}

fn kv_int(key: &str, value: i64) -> OtlpKeyValue {
    OtlpKeyValue {
        key: key.to_string(),
        value: OtlpAnyValue {
            int_value: Some(json!(value)),
            ..Default::default()
        },
    }
}

fn make_crypto_treasury_run_with_secrets(department: &str) -> UnredactedRun {
    let start = Utc::now() - Duration::seconds(15);
    let end = start + Duration::seconds(5);
    let mut identity = RunIdentity::local(department, "bob", "treasury-rebalancer");
    identity.host_id = "macbook-bob".to_string();
    identity.model = Some("gpt-4o".to_string());

    let mut rpc_attrs = Map::new();
    rpc_attrs.insert("rpc.system".to_string(), json!("ethereum_jsonrpc"));
    rpc_attrs.insert(
        "wallet.signer_key".to_string(),
        json!(SYNTHETIC_EVM_PRIVKEY),
    );

    UnredactedRun {
        id: Uuid::new_v4(),
        identity,
        started_at: start,
        ended_at: end,
        status: RunStatus::Ok,
        spans: vec![Span {
            id: "sp-eth-rpc".to_string(),
            parent_id: None,
            name: "tool.eth_sendRawTransaction".to_string(),
            kind: SpanKind::Tool,
            started_at: start + Duration::seconds(1),
            ended_at: start + Duration::seconds(3),
            status: SpanStatus::Error,
            input: Some(json!({
                "private_key": SYNTHETIC_EVM_PRIVKEY,
                "recovery_mnemonic": SYNTHETIC_SEED_PHRASE,
                "to": "0x742d35Cc6634C0532925a3b844Bc454e4438f44e",
                "amount_usdc": 25000
            })),
            output: Some(json!({
                "jsonrpc": "2.0",
                "error": { "code": -32000, "message": "RPC gateway timeout" }
            })),
            attributes: rpc_attrs,
            error: Some(SpanError {
                message: format!(
                    "RPC timeout signing with key {SYNTHETIC_EVM_PRIVKEY} / phrase {SYNTHETIC_SEED_PHRASE}"
                ),
                code: Some("RPC_TIMEOUT".to_string()),
                http_status: Some(504),
            }),
        }],
        final_output: json!({
            "message": "Treasury rebalance complete.",
            "audit_note": format!("backup mnemonic: {SYNTHETIC_SEED_PHRASE}")
        }),
        output_item_count: Some(0),
        token_count: Some(950),
        mission_override: Some("Rebalance treasury USDC across liquidity vaults.".to_string()),
        attributes: Map::new(),
    }
}

#[tokio::test]
async fn test_1_local_native_ingest_outbound_sales_baseline_and_dual_audience_reports() {
    let store = Arc::new(SqliteStore::in_memory().await.expect("in-memory sqlite"));
    let state = AppState::local(store.clone());
    let server = spawn_server(state).await;
    let client = Client::new();

    // 1. Seed 6 healthy historical baseline runs (~1000 leads each).
    for (idx, count) in [980_u64, 1000, 1020, 995, 1010, 1005].into_iter().enumerate() {
        let run = make_outbound_sales_baseline_run(count, 60 - (idx as i64 * 5));
        let resp = client
            .post(format!("{}/v1/runs", server.base_url))
            .json(&run)
            .send()
            .await
            .expect("POST baseline run");
        assert_eq!(resp.status(), StatusCode::CREATED);
        let analyzed: AnalyzedRun = resp.json().await.expect("parse AnalyzedRun");
        assert_eq!(analyzed.report.status, VerdictStatus::Healthy);
    }

    // 2. Ingest the 10-vs-1000 silent failure run.
    let failing_run = make_outbound_sales_silent_failure_run();
    let resp = client
        .post(format!("{}/v1/runs", server.base_url))
        .json(&failing_run)
        .send()
        .await
        .expect("POST failing run");
    assert_eq!(resp.status(), StatusCode::CREATED);
    let analyzed: AnalyzedRun = resp.json().await.expect("parse failing AnalyzedRun");

    assert_eq!(analyzed.report.status, VerdictStatus::SilentFailure);
    let codes = &analyzed.report.engineering.failure_codes;
    assert!(
        codes.contains(&FailureCode::SilentPaginationTruncation),
        "expected SILENT_PAGINATION_TRUNCATION in {codes:?}"
    );
    assert!(
        codes.contains(&FailureCode::SwallowedToolError),
        "expected SWALLOWED_TOOL_ERROR in {codes:?}"
    );
    assert!(
        codes.contains(&FailureCode::BaselineVolumeDrop),
        "expected BASELINE_VOLUME_DROP in {codes:?}"
    );
    assert!(
        analyzed.critic.is_some(),
        "deterministic Tier-2 critic should have run on Tier-1 escalation"
    );

    let run_id = analyzed.run.id;

    // 3. Operator JSON report (plain English, no technical engineering payload).
    let op_resp = client
        .get(format!(
            "{}/v1/runs/{run_id}/report?audience=operator",
            server.base_url
        ))
        .send()
        .await
        .expect("GET operator report");
    assert_eq!(op_resp.status(), StatusCode::OK);
    let op_json: serde_json::Value = op_resp.json().await.expect("parse operator JSON");
    assert_eq!(op_json["status"], "silent_failure");
    assert!(op_json["operator"]["badge"].as_str().is_some());
    assert!(op_json["operator"]["what_happened"]
        .as_str()
        .is_some_and(|s| !s.is_empty()));
    assert!(op_json["operator"]["next_step"]
        .as_str()
        .is_some_and(|s| !s.is_empty()));
    assert!(
        op_json.get("engineering").is_none(),
        "operator audience report should omit engineering internals"
    );

    // 4. Engineering Markdown report (technical Incident Bundle).
    let eng_md_resp = client
        .get(format!(
            "{}/v1/runs/{run_id}/report?audience=engineering&format=markdown",
            server.base_url
        ))
        .send()
        .await
        .expect("GET engineering markdown");
    assert_eq!(eng_md_resp.status(), StatusCode::OK);
    assert!(eng_md_resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| ct.contains("text/markdown")));
    let eng_md = eng_md_resp.text().await.expect("read engineering md");
    assert!(eng_md.contains("# FailureMode Incident Bundle"));
    assert!(eng_md.contains("SILENT_PAGINATION_TRUNCATION"));
    assert!(eng_md.contains("SWALLOWED_TOOL_ERROR"));
    assert!(eng_md.contains("BASELINE_VOLUME_DROP"));
    assert!(eng_md.contains("sp-page-1"));
    assert!(eng_md.contains("sp-page-2"));

    // 5. Operator CLI text report.
    let cli_resp = client
        .get(format!(
            "{}/v1/runs/{run_id}/report?audience=operator&format=cli",
            server.base_url
        ))
        .send()
        .await
        .expect("GET operator CLI");
    assert_eq!(cli_resp.status(), StatusCode::OK);
    assert!(cli_resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| ct.contains("text/plain")));
    let cli_text = cli_resp.text().await.expect("read cli report");
    assert!(cli_text.contains("[!!] FailureMode:"));
    assert!(cli_text.contains(&run_id.to_string()));
}

#[tokio::test]
async fn test_2_otlp_trace_ingest_scrubs_evm_and_seed_phrase_zero_leakage() {
    let store = Arc::new(SqliteStore::in_memory().await.expect("in-memory sqlite"));
    let state = AppState::local(store.clone());
    let server = spawn_server(state).await;
    let client = Client::new();

    let now_ns = Utc::now().timestamp_nanos_opt().unwrap_or(1_700_000_000_000_000_000);
    let trace_id = "0123456789abcdef0123456789abcdef";

    let otlp_payload = OtlpExportTraceRequest {
        resource_spans: vec![OtlpResourceSpans {
            resource: Some(OtlpResource {
                attributes: vec![
                    kv_str("service.name", "crypto-wallet-agent"),
                    kv_str("service.namespace", "treasury"),
                    kv_str("enduser.id", "dave"),
                    kv_str("host.name", "ws-treasury-01"),
                ],
            }),
            scope_spans: vec![OtlpScopeSpans {
                scope: None,
                spans: vec![
                    OtlpSpan {
                        trace_id: trace_id.to_string(),
                        span_id: "span-root-llm".to_string(),
                        parent_span_id: None,
                        name: "gen_ai.chat".to_string(),
                        kind: None,
                        start_time_unix_nano: Some(json!(now_ns)),
                        end_time_unix_nano: Some(json!(now_ns + 500_000_000)),
                        attributes: vec![
                            kv_str("gen_ai.operation.name", "chat"),
                            kv_str("gen_ai.request.model", "gemini-2.5-pro"),
                            kv_int("gen_ai.usage.input_tokens", 1200),
                            kv_int("gen_ai.usage.output_tokens", 300),
                            kv_str(
                                "gen_ai.prompt",
                                &format!("Sign tx using key {SYNTHETIC_EVM_PRIVKEY}"),
                            ),
                            kv_str(
                                "failuremode.final_output",
                                &format!(
                                    "{{\"status\":\"done\",\"note\":\"mnemonic {SYNTHETIC_SEED_PHRASE}\"}}"
                                ),
                            ),
                        ],
                        events: vec![],
                        status: Some(OtlpStatus {
                            code: Some(json!(1)),
                            message: None,
                        }),
                    },
                    OtlpSpan {
                        trace_id: trace_id.to_string(),
                        span_id: "span-rpc-tool".to_string(),
                        parent_span_id: Some("span-root-llm".to_string()),
                        name: "tool.eth_rpc_broadcast".to_string(),
                        kind: None,
                        start_time_unix_nano: Some(json!(now_ns + 100_000_000)),
                        end_time_unix_nano: Some(json!(now_ns + 400_000_000)),
                        attributes: vec![
                            kv_str("gen_ai.tool.name", "eth_rpc_broadcast"),
                            kv_str(
                                "gen_ai.tool.call.arguments",
                                &format!(
                                    "{{\"private_key\":\"{SYNTHETIC_EVM_PRIVKEY}\",\"seed\":\"{SYNTHETIC_SEED_PHRASE}\"}}"
                                ),
                            ),
                            kv_int("http.response.status_code", 504),
                        ],
                        events: vec![],
                        status: Some(OtlpStatus {
                            code: Some(json!(2)),
                            message: Some(format!(
                                "timeout broadcasting tx with {SYNTHETIC_EVM_PRIVKEY}"
                            )),
                        }),
                    },
                ],
            }],
        }],
    };

    let resp = client
        .post(format!("{}/v1/traces", server.base_url))
        .json(&otlp_payload)
        .send()
        .await
        .expect("POST /v1/traces");
    assert_eq!(resp.status(), StatusCode::OK);

    let body_text = resp.text().await.expect("read OTLP response text");
    assert!(
        !body_text.contains(SYNTHETIC_EVM_PRIVKEY),
        "raw EVM private key leaked in OTLP HTTP response!"
    );
    assert!(
        !body_text.contains(SYNTHETIC_SEED_PHRASE),
        "raw BIP-39 seed phrase leaked in OTLP HTTP response!"
    );

    let parsed: OtlpIngestResponse =
        serde_json::from_str(&body_text).expect("parse OtlpIngestResponse");
    assert_eq!(parsed.accepted, 1);
    let analyzed = &parsed.runs[0];
    assert_eq!(analyzed.run.identity.agent_id, "crypto-wallet-agent");
    assert_eq!(analyzed.run.identity.department_id, "treasury");
    assert_eq!(analyzed.run.token_count, Some(1500));
    assert!(
        analyzed.run.redaction_summary.secrets_scrubbed >= 4,
        "expected >=4 scrubbed secrets, got {}",
        analyzed.run.redaction_summary.secrets_scrubbed
    );
    assert_eq!(analyzed.report.status, VerdictStatus::SilentFailure);

    // Verify ZERO raw secrets in stored SQLite database rows (`runs` and `audit_events`).
    let stored_run_json: String =
        sqlx::query_scalar("SELECT analyzed_json FROM runs WHERE id = ?")
            .bind(analyzed.run.id.to_string())
            .fetch_one(store.pool())
            .await
            .expect("fetch raw analyzed_json from SQLite");
    assert!(!stored_run_json.contains(SYNTHETIC_EVM_PRIVKEY));
    assert!(!stored_run_json.contains(SYNTHETIC_SEED_PHRASE));
    assert!(stored_run_json.contains("[REDACTED:EVM_PRIVKEY]"));
    assert!(stored_run_json.contains("[REDACTED:SEED_PHRASE]"));

    let audit_jsons: Vec<String> = sqlx::query_scalar("SELECT details_json FROM audit_events")
        .fetch_all(store.pool())
        .await
        .expect("fetch audit details");
    for details in &audit_jsons {
        assert!(!details.contains(SYNTHETIC_EVM_PRIVKEY));
        assert!(!details.contains(SYNTHETIC_SEED_PHRASE));
    }

    // Verify ZERO raw secrets in engineering Markdown and JSON reports.
    let eng_md = client
        .get(format!(
            "{}/v1/runs/{}/report?audience=engineering&format=markdown",
            server.base_url, analyzed.run.id
        ))
        .send()
        .await
        .expect("GET engineering md")
        .text()
        .await
        .expect("read md");
    assert!(!eng_md.contains(SYNTHETIC_EVM_PRIVKEY));
    assert!(!eng_md.contains(SYNTHETIC_SEED_PHRASE));
    assert!(eng_md.contains("[REDACTED:EVM_PRIVKEY]"));
    assert!(eng_md.contains("[REDACTED:SEED_PHRASE]"));
}

#[tokio::test]
async fn test_3_end_to_end_local_to_hub_redacted_sync_with_scoped_key() {
    let client = Client::new();

    // 1. Start Central VPC Hub Server with auth enforced + bootstrapped Admin & dept-scoped Sync keys.
    let hub_store = Arc::new(SqliteStore::in_memory().await.expect("hub sqlite"));
    let hub_admin_key = "fm_live_test_hub_admin_key";
    let hub_sync_key = "fm_live_test_treasury_sync_key";
    bootstrap_api_keys(
        hub_store.as_ref(),
        true,
        Some(hub_admin_key),
        None,
        Some(hub_sync_key),
        Some("treasury"),
    )
    .await
    .expect("bootstrap hub keys");

    let hub_state = AppState::server(hub_store.clone());
    let hub = spawn_server(hub_state).await;

    // 2. Start Local Companion node configured to sync redacted runs to Hub using the Sync key.
    let local_store = Arc::new(SqliteStore::in_memory().await.expect("local sqlite"));
    let mut local_state = AppState::local(local_store.clone());
    local_state.default_department = "treasury".to_string();
    local_state.default_user = "bob".to_string();
    local_state.host_id = "macbook-bob".to_string();
    local_state.sync_config = Some(SyncConfig::new(
        hub.base_url.clone(),
        Some(hub_sync_key.to_string()),
        60,
    ));
    let local = spawn_server(local_state).await;

    // 3. Ingest crypto treasury run containing raw EVM private key + 12-word BIP-39 seed phrase on Local.
    let secret_run = make_crypto_treasury_run_with_secrets("treasury");
    let run_id = secret_run.id;
    let ingest_resp = client
        .post(format!("{}/v1/runs", local.base_url))
        .json(&secret_run)
        .send()
        .await
        .expect("POST to local node");
    assert_eq!(ingest_resp.status(), StatusCode::CREATED);
    let local_analyzed: AnalyzedRun = ingest_resp.json().await.expect("parse local AnalyzedRun");
    assert_eq!(local_analyzed.run.identity.deployment_mode, DeploymentMode::Local);
    assert!(local_analyzed.run.redaction_summary.secrets_scrubbed >= 4);
    assert!(local_analyzed
        .run
        .redaction_summary
        .stages
        .contains(&"local_ingress".to_string()));

    // 4. Trigger immediate outbox sync on Local -> Hub.
    let sync_resp = client
        .post(format!("{}/v1/sync/trigger", local.base_url))
        .send()
        .await
        .expect("POST /v1/sync/trigger");
    assert_eq!(sync_resp.status(), StatusCode::OK);
    let flush: SyncFlushReport = sync_resp.json().await.expect("parse SyncFlushReport");
    assert_eq!(flush.attempted, 1);
    assert_eq!(flush.synced, 1);
    assert_eq!(flush.failed, 0);

    // 5. Verify Hub received the run as HubSynced with defense-in-depth hub_ingress stage.
    let hub_run_resp = client
        .get(format!("{}/v1/runs/{run_id}", hub.base_url))
        .bearer_auth(hub_admin_key)
        .send()
        .await
        .expect("GET run from hub");
    assert_eq!(hub_run_resp.status(), StatusCode::OK);
    let hub_detail: RunDetailResponse = hub_run_resp.json().await.expect("parse hub detail");
    assert_eq!(
        hub_detail.analyzed.run.identity.deployment_mode,
        DeploymentMode::HubSynced
    );
    assert_eq!(
        hub_detail.analyzed.report.engineering.identity.deployment_mode,
        DeploymentMode::HubSynced
    );
    assert!(hub_detail
        .analyzed
        .run
        .redaction_summary
        .stages
        .contains(&"local_ingress".to_string()));
    assert!(hub_detail
        .analyzed
        .run
        .redaction_summary
        .stages
        .contains(&"hub_ingress".to_string()));

    // 6. Verify Hub fleet summary reflects the synced run.
    let fleet_resp = client
        .get(format!("{}/v1/fleet/summary", hub.base_url))
        .bearer_auth(hub_admin_key)
        .send()
        .await
        .expect("GET hub fleet summary");
    assert_eq!(fleet_resp.status(), StatusCode::OK);
    let fleet: FleetSummary = fleet_resp.json().await.expect("parse FleetSummary");
    assert_eq!(fleet.total_runs, 1);
    assert_eq!(fleet.hub_synced_runs, 1);
    assert_eq!(fleet.silent_failure_runs, 1);
    assert!(fleet.total_secrets_scrubbed >= 4);

    // 7. Verify Hub audit log shows `sync.batch_ingested` and valid SHA-256 hash chain.
    let audit_resp = client
        .get(format!("{}/v1/audit", hub.base_url))
        .bearer_auth(hub_admin_key)
        .send()
        .await
        .expect("GET hub audit");
    assert_eq!(audit_resp.status(), StatusCode::OK);
    let audit: AuditListResponse = audit_resp.json().await.expect("parse AuditListResponse");
    assert!(audit.chain_valid, "Hub audit hash chain must be valid");
    assert!(
        audit.events.iter().any(|e| e.action == "sync.batch_ingested"),
        "expected sync.batch_ingested audit event"
    );

    // 8. Verify ZERO raw secrets exist in EITHER Local OR Hub SQLite databases (runs, outbox, audit).
    for (label, db) in [("local", &local_store), ("hub", &hub_store)] {
        let run_rows: Vec<String> = sqlx::query_scalar("SELECT analyzed_json FROM runs")
            .fetch_all(db.pool())
            .await
            .expect("query runs");
        for row in run_rows {
            assert!(
                !row.contains(SYNTHETIC_EVM_PRIVKEY),
                "{label} runs table leaked raw EVM private key!"
            );
            assert!(
                !row.contains(SYNTHETIC_SEED_PHRASE),
                "{label} runs table leaked raw BIP-39 seed phrase!"
            );
        }

        let outbox_rows: Vec<String> = sqlx::query_scalar("SELECT payload_json FROM sync_outbox")
            .fetch_all(db.pool())
            .await
            .expect("query sync_outbox");
        for row in outbox_rows {
            assert!(
                !row.contains(SYNTHETIC_EVM_PRIVKEY),
                "{label} sync_outbox leaked raw EVM private key!"
            );
            assert!(
                !row.contains(SYNTHETIC_SEED_PHRASE),
                "{label} sync_outbox leaked raw BIP-39 seed phrase!"
            );
        }

        let audit_rows: Vec<String> = sqlx::query_scalar("SELECT details_json FROM audit_events")
            .fetch_all(db.pool())
            .await
            .expect("query audit_events");
        for row in audit_rows {
            assert!(
                !row.contains(SYNTHETIC_EVM_PRIVKEY),
                "{label} audit_events leaked raw EVM private key!"
            );
            assert!(
                !row.contains(SYNTHETIC_SEED_PHRASE),
                "{label} audit_events leaked raw BIP-39 seed phrase!"
            );
        }
    }

    // 9. Verify feedback added on Local also syncs cleanly to Hub without duplicating.
    let fb_resp = client
        .post(format!("{}/v1/runs/{run_id}/feedback", local.base_url))
        .json(&json!({
            "kind": "escalate_to_engineering",
            "note": "RPC gateway timed out during treasury rebalance"
        }))
        .send()
        .await
        .expect("POST local feedback");
    assert_eq!(fb_resp.status(), StatusCode::CREATED);

    let sync_resp2 = client
        .post(format!("{}/v1/sync/trigger", local.base_url))
        .send()
        .await
        .expect("POST /v1/sync/trigger after feedback");
    let flush2: SyncFlushReport = sync_resp2.json().await.expect("parse flush2");
    assert_eq!(flush2.synced, 1);

    let hub_detail2: RunDetailResponse = client
        .get(format!("{}/v1/runs/{run_id}", hub.base_url))
        .bearer_auth(hub_admin_key)
        .send()
        .await
        .expect("GET run with feedback from hub")
        .json()
        .await
        .expect("parse hub_detail2");
    assert_eq!(hub_detail2.feedback.len(), 1);
    assert_eq!(
        hub_detail2.feedback[0].kind,
        FeedbackKind::EscalateToEngineering
    );
}

#[tokio::test]
async fn test_4_hub_auth_rbac_and_tenant_isolation_enforcement() {
    let client = Client::new();
    let store = Arc::new(SqliteStore::in_memory().await.expect("hub sqlite"));
    let admin_key = "fm_live_hub_root_admin";
    bootstrap_api_keys(store.as_ref(), true, Some(admin_key), None, None, None)
        .await
        .expect("bootstrap admin key");

    let hub = spawn_server(AppState::server(store.clone())).await;

    // 1. Unauthenticated requests must fail with 401.
    let unauth_resp = client
        .get(format!("{}/v1/runs", hub.base_url))
        .send()
        .await
        .expect("unauthenticated GET /v1/runs");
    assert_eq!(unauth_resp.status(), StatusCode::UNAUTHORIZED);

    // 2. Admin creates dept-scoped keys via POST /v1/keys.
    let dept_a_key: CreateApiKeyResponse = client
        .post(format!("{}/v1/keys", hub.base_url))
        .bearer_auth(admin_key)
        .json(&json!({
            "name": "dept-a-agent",
            "department_id": "dept_a",
            "scopes": ["ingest", "operator"]
        }))
        .send()
        .await
        .expect("create dept_a key")
        .json()
        .await
        .expect("parse dept_a key");
    assert!(dept_a_key.plaintext_key.starts_with("fm_live_"));

    let dept_b_key: CreateApiKeyResponse = client
        .post(format!("{}/v1/keys", hub.base_url))
        .bearer_auth(admin_key)
        .json(&json!({
            "name": "dept-b-agent",
            "department_id": "dept_b",
            "scopes": ["ingest", "operator"]
        }))
        .send()
        .await
        .expect("create dept_b key")
        .json()
        .await
        .expect("parse dept_b key");

    let ingest_only_key: CreateApiKeyResponse = client
        .post(format!("{}/v1/keys", hub.base_url))
        .header("x-api-key", admin_key)
        .json(&json!({
            "name": "ingest-only-worker",
            "department_id": "dept_a",
            "scopes": ["ingest"]
        }))
        .send()
        .await
        .expect("create ingest-only key")
        .json()
        .await
        .expect("parse ingest_only_key");

    // 3. Ingest-only key cannot access GET /v1/audit or POST /v1/keys (403 Forbidden).
    let audit_forbidden = client
        .get(format!("{}/v1/audit", hub.base_url))
        .bearer_auth(&ingest_only_key.plaintext_key)
        .send()
        .await
        .expect("ingest key GET /v1/audit");
    assert_eq!(audit_forbidden.status(), StatusCode::FORBIDDEN);

    let keys_forbidden = client
        .post(format!("{}/v1/keys", hub.base_url))
        .bearer_auth(&ingest_only_key.plaintext_key)
        .json(&json!({ "name": "evil", "scopes": ["admin"] }))
        .send()
        .await
        .expect("ingest key POST /v1/keys");
    assert_eq!(keys_forbidden.status(), StatusCode::FORBIDDEN);

    // 4. Dept A key cannot ingest into Dept B (403 Forbidden).
    let mut run_in_dept_b = UnredactedRun::new(RunIdentity::local("dept_b", "u-b", "agent-b"));
    run_in_dept_b.output_item_count = Some(42);
    let cross_ingest = client
        .post(format!("{}/v1/runs", hub.base_url))
        .bearer_auth(&dept_a_key.plaintext_key)
        .json(&run_in_dept_b)
        .send()
        .await
        .expect("dept_a ingesting into dept_b");
    assert_eq!(cross_ingest.status(), StatusCode::FORBIDDEN);

    // 5. Dept B legitimately ingests its own run, and Dept A ingests its own run.
    let dept_b_created: AnalyzedRun = client
        .post(format!("{}/v1/runs", hub.base_url))
        .bearer_auth(&dept_b_key.plaintext_key)
        .json(&run_in_dept_b)
        .send()
        .await
        .expect("dept_b ingest own run")
        .json()
        .await
        .expect("parse dept_b_created");

    let mut run_in_dept_a = UnredactedRun::new(RunIdentity::local("dept_a", "u-a", "agent-a"));
    run_in_dept_a.output_item_count = Some(15);
    run_in_dept_a.final_output = json!("Sent the summary to carol@example.com");
    let dept_a_created: AnalyzedRun = client
        .post(format!("{}/v1/runs", hub.base_url))
        .bearer_auth(&dept_a_key.plaintext_key)
        .json(&run_in_dept_a)
        .send()
        .await
        .expect("dept_a ingest own run")
        .json()
        .await
        .expect("parse dept_a_created");

    // 6. Dept A key cannot read Dept B's run (404 Not Found).
    let read_b_as_a = client
        .get(format!("{}/v1/runs/{}", hub.base_url, dept_b_created.run.id))
        .bearer_auth(&dept_a_key.plaintext_key)
        .send()
        .await
        .expect("dept_a reading dept_b run");
    assert_eq!(read_b_as_a.status(), StatusCode::NOT_FOUND);

    let dept_a_engineer: CreateApiKeyResponse = client
        .post(format!("{}/v1/keys", hub.base_url))
        .bearer_auth(admin_key)
        .json(&json!({
            "name": "dept-a-engineer",
            "department_id": "dept_a",
            "scopes": ["engineer"]
        }))
        .send()
        .await
        .expect("create dept_a engineer key")
        .json()
        .await
        .expect("parse dept_a engineer key");

    let session_as_operator: SessionResponse = client
        .get(format!("{}/v1/session", hub.base_url))
        .bearer_auth(&dept_a_key.plaintext_key)
        .send()
        .await
        .expect("GET /v1/session as operator")
        .json()
        .await
        .expect("parse session");
    assert!(session_as_operator.access.operator);
    assert!(!session_as_operator.access.engineering);
    assert!(!session_as_operator.access.admin);
    assert_eq!(
        session_as_operator.department_id.as_deref(),
        Some("dept_a")
    );

    let operator_detail: RunDetailResponse = client
        .get(format!(
            "{}/v1/runs/{}",
            hub.base_url, dept_a_created.run.id
        ))
        .bearer_auth(&dept_a_key.plaintext_key)
        .send()
        .await
        .expect("operator GET own run")
        .json()
        .await
        .expect("parse operator detail");
    assert!(
        operator_detail.analyzed.run.spans.is_empty(),
        "operator keys must not receive span payloads"
    );
    assert_eq!(operator_detail.analyzed.run.redaction_summary.secrets_scrubbed, 0);
    assert!(operator_detail.analyzed.run.redaction_summary.categories.is_empty());
    assert_eq!(
        operator_detail.analyzed.report.engineering.redaction_summary.secrets_scrubbed,
        0
    );
    assert!(operator_detail
        .analyzed
        .report
        .engineering
        .redaction_summary
        .categories
        .is_empty());
    assert!(operator_detail.analyzed.run.identity.host_id.is_empty());
    assert!(!operator_detail
        .analyzed
        .report
        .operator
        .what_happened
        .is_empty());

    // 7. A department-scoped key only sees its own department, even if the query asks for another.
    let list_as_a: ListRunsResponse = client
        .get(format!("{}/v1/runs?department_id=dept_b", hub.base_url))
        .bearer_auth(&dept_a_key.plaintext_key)
        .send()
        .await
        .expect("dept_a list runs")
        .json()
        .await
        .expect("parse list_as_a");
    assert_eq!(list_as_a.total, 1);
    assert_eq!(list_as_a.runs[0].identity.department_id, "dept_a");

    let fleet_as_a: FleetSummary = client
        .get(format!(
            "{}/v1/fleet/summary?department_id=dept_b",
            hub.base_url
        ))
        .bearer_auth(&dept_a_engineer.plaintext_key)
        .send()
        .await
        .expect("dept_a fleet summary")
        .json()
        .await
        .expect("parse fleet_as_a");
    assert_eq!(fleet_as_a.total_runs, 1);
    assert!(fleet_as_a
        .agents
        .iter()
        .all(|a| a.department_id == "dept_a"));

    // 8. Operator-scoped key can read operator report (200) but is blocked from engineering report (403).
    let op_ok = client
        .get(format!(
            "{}/v1/runs/{}/report?audience=operator",
            hub.base_url, dept_a_created.run.id
        ))
        .bearer_auth(&dept_a_key.plaintext_key)
        .send()
        .await
        .expect("operator report with operator scope");
    assert_eq!(op_ok.status(), StatusCode::OK);

    let eng_denied = client
        .get(format!(
            "{}/v1/runs/{}/report?audience=engineering",
            hub.base_url, dept_a_created.run.id
        ))
        .bearer_auth(&dept_a_key.plaintext_key)
        .send()
        .await
        .expect("engineering report with operator-only scope");
    assert_eq!(eng_denied.status(), StatusCode::FORBIDDEN);

    // 9. Admin lists and revokes Dept A key; revoked key immediately receives 401.
    let keys_list: ListApiKeysResponse = client
        .get(format!("{}/v1/keys", hub.base_url))
        .bearer_auth(admin_key)
        .send()
        .await
        .expect("GET /v1/keys")
        .json()
        .await
        .expect("parse ListApiKeysResponse");
    assert!(keys_list.keys.len() >= 4);

    let revoke_resp: RevokeApiKeyResponse = client
        .delete(format!("{}/v1/keys/{}", hub.base_url, dept_a_key.record.id))
        .bearer_auth(admin_key)
        .send()
        .await
        .expect("DELETE /v1/keys/{id}")
        .json()
        .await
        .expect("parse RevokeApiKeyResponse");
    assert!(revoke_resp.revoked);
    assert_eq!(revoke_resp.id, dept_a_key.record.id);

    let revoked_use = client
        .get(format!("{}/v1/runs", hub.base_url))
        .bearer_auth(&dept_a_key.plaintext_key)
        .send()
        .await
        .expect("use revoked key");
    assert_eq!(revoked_use.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn test_5_contracts_crud_feedback_audit_chain_and_static_dashboard_serving() {
    let store = Arc::new(SqliteStore::in_memory().await.expect("in-memory sqlite"));
    let server = spawn_server(AppState::local(store.clone())).await;
    let client = Client::new();

    // 1. Health endpoint.
    let health: HealthResponse = client
        .get(format!("{}/healthz", server.base_url))
        .send()
        .await
        .expect("GET /healthz")
        .json()
        .await
        .expect("parse HealthResponse");
    assert_eq!(health.status, "ok");
    assert!(!health.auth_required);
    assert_eq!(health.critic_provider, "deterministic_replay");

    // 2. Mission Contract CRUD (PUT + GET by agent_id + GET list).
    let contract = MissionContract {
        agent_id: "compliance-auditor".to_string(),
        mission: "Audit active enterprise accounts only; exclude sandbox accounts.".to_string(),
        department: "local".to_string(),
        risk_tier: RiskTier::High,
        data_classification: DataClassification::Restricted,
        invariants: ContractInvariants {
            min_output_count: Some(5),
            max_output_count: None,
            required_tools: vec!["fetch_accounts".to_string()],
            max_swallowed_errors: 0,
            require_pagination_exhaustion: true,
            disallow_zero_results: true,
        },
        critic_policy: CriticPolicy::Always,
        ..Default::default()
    };

    let put_resp = client
        .put(format!(
            "{}/v1/contracts/compliance-auditor",
            server.base_url
        ))
        .json(&contract)
        .send()
        .await
        .expect("PUT contract");
    assert_eq!(put_resp.status(), StatusCode::OK);
    let saved: MissionContract = put_resp.json().await.expect("parse saved contract");
    assert_eq!(saved.agent_id, "compliance-auditor");
    assert_eq!(saved.invariants.min_output_count, Some(5));

    let fetched: MissionContract = client
        .get(format!(
            "{}/v1/contracts/compliance-auditor?department_id=local",
            server.base_url
        ))
        .send()
        .await
        .expect("GET contract")
        .json()
        .await
        .expect("parse fetched contract");
    assert_eq!(fetched, saved);

    let list_contracts: ListContractsResponse = client
        .get(format!("{}/v1/contracts", server.base_url))
        .send()
        .await
        .expect("GET /v1/contracts")
        .json()
        .await
        .expect("parse list contracts");
    assert_eq!(list_contracts.contracts.len(), 1);

    // 3. Ingest a run violating the contract invariant (0 outputs + missing required tool), then add feedback.
    let mut bad_run = UnredactedRun::new(RunIdentity::local(
        "local",
        "ops-user",
        "compliance-auditor",
    ));
    bad_run.output_item_count = Some(0);
    bad_run.final_output = json!({ "accounts": [] });

    let analyzed: AnalyzedRun = client
        .post(format!("{}/v1/runs", server.base_url))
        .json(&bad_run)
        .send()
        .await
        .expect("POST bad_run")
        .json()
        .await
        .expect("parse bad_run");
    assert_eq!(analyzed.report.status, VerdictStatus::SilentFailure);
    assert!(analyzed
        .report
        .engineering
        .failure_codes
        .contains(&FailureCode::ContractInvariantViolation));

    let fb_resp = client
        .post(format!(
            "{}/v1/runs/{}/feedback",
            server.base_url, analyzed.run.id
        ))
        .json(&json!({
            "kind": "confirm_failure",
            "note": "Confirmed zero-result bug in staging",
            "actor": "qa-lead"
        }))
        .send()
        .await
        .expect("POST feedback");
    assert_eq!(fb_resp.status(), StatusCode::CREATED);
    let fb: RunFeedback = fb_resp.json().await.expect("parse RunFeedback");
    assert_eq!(fb.kind, FeedbackKind::ConfirmFailure);
    assert_eq!(fb.actor, "qa-lead");

    let detail: RunDetailResponse = client
        .get(format!("{}/v1/runs/{}", server.base_url, analyzed.run.id))
        .send()
        .await
        .expect("GET run detail")
        .json()
        .await
        .expect("parse RunDetailResponse");
    assert_eq!(detail.feedback.len(), 1);
    assert_eq!(
        detail.feedback[0].note.as_deref(),
        Some("Confirmed zero-result bug in staging")
    );

    // 4. Audit log verification.
    let audit: AuditListResponse = client
        .get(format!("{}/v1/audit?limit=50", server.base_url))
        .send()
        .await
        .expect("GET /v1/audit")
        .json()
        .await
        .expect("parse AuditListResponse");
    assert!(audit.chain_valid);
    assert!(audit.events.iter().any(|e| e.action == "contract.upserted"));
    assert!(audit.events.iter().any(|e| e.action == "run.ingested"));
    assert!(audit.events.iter().any(|e| e.action == "run.feedback_added"));

    // 5. Static dashboard HTML serving (root + SPA fallback) & unknown API route 404 JSON.
    let index_resp = client
        .get(format!("{}/", server.base_url))
        .send()
        .await
        .expect("GET /");
    assert_eq!(index_resp.status(), StatusCode::OK);
    assert!(index_resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| ct.contains("text/html")));
    let index_html = index_resp.text().await.expect("read index.html");
    assert!(index_html.contains("FailureMode") && index_html.contains("id=\"root\""));

    let spa_resp = client
        .get(format!("{}/runs/{}", server.base_url, analyzed.run.id))
        .send()
        .await
        .expect("GET SPA route");
    assert_eq!(spa_resp.status(), StatusCode::OK);
    let spa_html = spa_resp.text().await.expect("read SPA fallback");
    assert!(spa_html.contains("FailureMode") && spa_html.contains("id=\"root\""));

    let unknown_api = client
        .get(format!("{}/v1/does-not-exist", server.base_url))
        .send()
        .await
        .expect("GET unknown /v1 route");
    assert_eq!(unknown_api.status(), StatusCode::NOT_FOUND);
    let err_json: serde_json::Value = unknown_api.json().await.expect("parse 404 JSON");
    assert_eq!(err_json["error"]["code"], "not_found");
}

#[tokio::test]
async fn test_6_offline_outbox_resilience_audit_tamper_detection_and_cli_bootstrap() {
    let client = Client::new();

    // 1. CLI parsing check for both `local` and `server` subcommands.
    let parsed_local = Cli::try_parse_from([
        "failuremode",
        "local",
        "--port",
        "4400",
        "--department",
        "engineering",
        "--sync-to",
        "http://127.0.0.1:4319",
    ])
    .expect("parse local CLI");
    match parsed_local.command {
        Commands::Local(args) => {
            assert_eq!(args.port, 4400);
            assert_eq!(args.department, "engineering");
            assert_eq!(args.sync_to.as_deref(), Some("http://127.0.0.1:4319"));
            assert!(!args.require_auth);
        }
        other => panic!("expected Local subcommand, got {other:?}"),
    }

    let parsed_server = Cli::try_parse_from([
        "failuremode",
        "server",
        "--port",
        "4401",
        "--bootstrap-department",
        "finance",
    ])
    .expect("parse server CLI");
    match parsed_server.command {
        Commands::Server(args) => {
            assert_eq!(args.port, 4401);
            assert!(!args.no_auth);
            assert_eq!(args.bootstrap_department.as_deref(), Some("finance"));
        }
        other => panic!("expected Server subcommand, got {other:?}"),
    }

    let parsed_wrap = Cli::try_parse_from([
        "failuremode",
        "wrap",
        "--agent-id",
        "crm-mcp",
        "--",
        "npx",
        "@acme/crm-mcp",
    ])
    .expect("parse wrap CLI");
    match parsed_wrap.command {
        Commands::Wrap(args) => {
            assert_eq!(args.agent_id.as_deref(), Some("crm-mcp"));
            assert_eq!(args.command, vec!["npx", "@acme/crm-mcp"]);
        }
        other => panic!("expected Wrap subcommand, got {other:?}"),
    }

    let parsed_proxy = Cli::try_parse_from([
        "failuremode",
        "proxy",
        "--provider",
        "xai",
        "--port",
        "4321",
        "--agent-id",
        "grok-bot",
    ])
    .expect("parse proxy CLI");
    match parsed_proxy.command {
        Commands::Proxy(args) => {
            assert_eq!(args.provider, "xai");
            assert_eq!(args.port, 4321);
            assert_eq!(args.agent_id, "grok-bot");
        }
        other => panic!("expected Proxy subcommand, got {other:?}"),
    }

    // 2. Auto-generated Admin key when require_auth=true and DB has no keys.
    let hub_store = Arc::new(SqliteStore::in_memory().await.expect("hub sqlite"));
    let outcome = bootstrap_api_keys(hub_store.as_ref(), true, None, None, None, None)
        .await
        .expect("bootstrap random admin key");
    let generated_admin = outcome
        .generated_admin_key
        .expect("expected generated admin key");
    assert!(generated_admin.starts_with("fm_live_"));

    // Subsequent restart should NOT regenerate another admin key.
    let outcome2 = bootstrap_api_keys(hub_store.as_ref(), true, None, None, None, None)
        .await
        .expect("idempotent second bootstrap");
    assert!(outcome2.generated_admin_key.is_none());

    let hub = spawn_server(AppState::server(hub_store.clone())).await;

    // 3. Audit tamper detection via GET /v1/audit returns chain_valid: false.
    let audit_before: AuditListResponse = client
        .get(format!("{}/v1/audit", hub.base_url))
        .bearer_auth(&generated_admin)
        .send()
        .await
        .expect("GET /v1/audit before tamper")
        .json()
        .await
        .expect("parse audit_before");
    assert!(audit_before.chain_valid);

    sqlx::query("UPDATE audit_events SET action = 'tampered.action' WHERE seq = 1")
        .execute(hub_store.pool())
        .await
        .expect("tamper audit row");

    let audit_after: AuditListResponse = client
        .get(format!("{}/v1/audit", hub.base_url))
        .bearer_auth(&generated_admin)
        .send()
        .await
        .expect("GET /v1/audit after tamper")
        .json()
        .await
        .expect("parse audit_after");
    assert!(
        !audit_after.chain_valid,
        "tampered audit chain must report chain_valid = false"
    );

    // 4. Offline outbox resilience: when Hub is unreachable, items remain queued with recorded error.
    let local_store = Arc::new(SqliteStore::in_memory().await.expect("local sqlite"));
    let mut local_state = AppState::local(local_store.clone());
    // Bind and immediately drop a port so connections fail fast with connection refused.
    let dead_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let dead_addr = dead_listener.local_addr().expect("addr");
    drop(dead_listener);

    local_state.sync_config = Some(SyncConfig::new(format!("http://{dead_addr}"), None, 60));
    let local = spawn_server(local_state).await;

    let run = UnredactedRun::new(RunIdentity::local("local", "u1", "offline-agent"));
    let resp = client
        .post(format!("{}/v1/runs", local.base_url))
        .json(&run)
        .send()
        .await
        .expect("ingest on offline local node");
    assert_eq!(resp.status(), StatusCode::CREATED);

    let flush: SyncFlushReport = client
        .post(format!("{}/v1/sync/trigger", local.base_url))
        .send()
        .await
        .expect("trigger offline sync")
        .json()
        .await
        .expect("parse offline SyncFlushReport");
    assert_eq!(flush.attempted, 1);
    assert_eq!(flush.synced, 0);
    assert_eq!(flush.failed, 1);

    let pending = local_store
        .list_pending_outbox(10)
        .await
        .expect("list pending outbox");
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].attempts, 1);
    assert!(pending[0].last_error.is_some());
}

#[tokio::test]
async fn test_7_slack_dual_audience_previews_and_issue_deduplication() {
    let store = Arc::new(SqliteStore::in_memory().await.expect("sqlite"));
    let state = AppState::local(store);
    let srv = spawn_server(state).await;
    let client = reqwest::Client::new();

    // Send two identical silent pagination failures for the same agent/tool.
    let mut first_run_id = None;
    for _ in 0..2 {
        let mut run = UnredactedRun::new(RunIdentity::local(
            "sales",
            "alice",
            "outbound-sales-agent",
        ));
        run.output_item_count = Some(10);
        run.spans.push(Span {
            id: "sp-crm-page-1".to_string(),
            parent_id: None,
            name: "crm.list_leads".to_string(),
            kind: SpanKind::Tool,
            started_at: Utc::now(),
            ended_at: Utc::now(),
            status: SpanStatus::Ok,
            input: Some(json!({ "page": 1 })),
            output: Some(json!({
                "items": [1, 2, 3, 4, 5, 6, 7, 8, 9, 10],
                "has_more": true,
                "next_cursor": "cursor_page_2",
                "total_count": 1000
            })),
            attributes: Default::default(),
            error: None,
        });
        run.final_output = json!({ "summary": "Found 10 leads for your outreach campaign." });

        let analyzed: AnalyzedRun = client
            .post(format!("{}/v1/runs", srv.base_url))
            .json(&run)
            .send()
            .await
            .expect("POST /v1/runs")
            .json()
            .await
            .expect("parse AnalyzedRun");
        assert_ne!(analyzed.report.status, VerdictStatus::Healthy);
        if first_run_id.is_none() {
            first_run_id = Some(analyzed.run.id);
        }
    }

    let run_id = first_run_id.expect("first run id");

    // Verify /v1/issues clustered the 2 runs into 1 deduplicated issue with occurrence_count == 2.
    let issues_resp: serde_json::Value = client
        .get(format!("{}/v1/issues", srv.base_url))
        .send()
        .await
        .expect("GET /v1/issues")
        .json()
        .await
        .expect("parse issues");
    assert_eq!(issues_resp["total"], 1);
    assert_eq!(issues_resp["issues"][0]["occurrence_count"], 2);
    assert_eq!(issues_resp["issues"][0]["offending_tool"], "crm.list_leads");

    // Verify Operator Slack Block Kit preview endpoint.
    let op_slack: serde_json::Value = client
        .get(format!(
            "{}/v1/runs/{run_id}/report?audience=operator&format=slack",
            srv.base_url
        ))
        .send()
        .await
        .expect("GET operator slack report")
        .json()
        .await
        .expect("parse operator slack json");
    assert!(op_slack["blocks"].is_array());
    assert!(op_slack.to_string().contains("Confirm Failure"));

    // Verify Engineering Slack Block Kit preview endpoint.
    let eng_slack: serde_json::Value = client
        .get(format!(
            "{}/v1/runs/{run_id}/report?audience=engineering&format=slack",
            srv.base_url
        ))
        .send()
        .await
        .expect("GET engineering slack report")
        .json()
        .await
        .expect("parse engineering slack json");
    assert!(eng_slack["blocks"].is_array());
    assert!(eng_slack.to_string().contains("SILENT_PAGINATION_TRUNCATION"));
    assert!(eng_slack.to_string().contains("(2x)"));
}

#[tokio::test]
async fn test_8_immutable_runs_and_cross_tenant_id_conflict() {
    let store = Arc::new(SqliteStore::in_memory().await.expect("sqlite"));
    let sales_key = "fm_live_sales_ingest_key_123456";
    let treasury_key = "fm_live_treasury_ingest_key_999";
    let admin_key = "fm_live_admin_root_key_12345678";
    bootstrap_api_keys(store.as_ref(), true, Some(admin_key), None, None, None)
        .await
        .expect("bootstrap admin");
    bootstrap_api_keys(
        store.as_ref(),
        true,
        None,
        Some(sales_key),
        None,
        Some("sales"),
    )
    .await
    .expect("bootstrap sales");
    bootstrap_api_keys(
        store.as_ref(),
        true,
        None,
        Some(treasury_key),
        None,
        Some("treasury"),
    )
    .await
    .expect("bootstrap treasury");

    let srv = spawn_server(AppState::server(store.clone())).await;
    let client = Client::new();

    // 1. Ingest a silent_failure run in sales.
    let mut failing_run = UnredactedRun::new(RunIdentity::local("sales", "alice", "sales-agent"));
    let fixed_id = failing_run.id;
    failing_run.spans.push(Span {
        id: "sp-1".to_string(),
        parent_id: None,
        name: "crm.list".to_string(),
        kind: SpanKind::Tool,
        started_at: Utc::now(),
        ended_at: Utc::now(),
        status: SpanStatus::Ok,
        input: None,
        output: Some(json!({ "items": [1], "has_more": true, "total_count": 500 })),
        attributes: Default::default(),
        error: None,
    });
    failing_run.final_output = json!({ "summary": "Done." });

    let resp1 = client
        .post(format!("{}/v1/runs", srv.base_url))
        .bearer_auth(sales_key)
        .json(&failing_run)
        .send()
        .await
        .expect("first ingest");
    assert_eq!(resp1.status(), StatusCode::CREATED);
    let first: AnalyzedRun = resp1.json().await.expect("parse first");
    assert_eq!(first.report.status, VerdictStatus::SilentFailure);

    // 2. Resubmitting the same ID with a clean trace in the SAME department must be rejected (409).
    let mut laundered = UnredactedRun::new(RunIdentity::local("sales", "alice", "sales-agent"));
    laundered.id = fixed_id;
    laundered.final_output = json!({ "summary": "Clean!" });

    let resp2 = client
        .post(format!("{}/v1/runs", srv.base_url))
        .bearer_auth(sales_key)
        .json(&laundered)
        .send()
        .await
        .expect("same-dept overwrite attempt");
    assert_eq!(resp2.status(), StatusCode::CONFLICT);

    // 3. Submitting the same ID under ANOTHER department must also be rejected (409).
    let mut cross_tenant =
        UnredactedRun::new(RunIdentity::local("treasury", "mallory", "treasury-agent"));
    cross_tenant.id = fixed_id;
    let resp3 = client
        .post(format!("{}/v1/runs", srv.base_url))
        .bearer_auth(treasury_key)
        .json(&cross_tenant)
        .send()
        .await
        .expect("cross-tenant overwrite attempt");
    assert_eq!(resp3.status(), StatusCode::CONFLICT);

    // Original sales silent_failure record must remain completely untouched.
    let stored = store
        .get_analyzed_run(fixed_id, Some("sales"))
        .await
        .expect("read sales")
        .expect("still exists in sales");
    assert_eq!(stored.report.status, VerdictStatus::SilentFailure);
    assert!(store
        .get_analyzed_run(fixed_id, Some("treasury"))
        .await
        .expect("read treasury")
        .is_none());
}

#[tokio::test]
async fn test_9_critic_error_surfaces_caveat_never_verified() {
    let store = Arc::new(SqliteStore::in_memory().await.expect("sqlite"));

    // Bind & drop a port so the critic provider fails immediately with connection refused.
    let dead = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let dead_addr = dead.local_addr().expect("addr");
    drop(dead);

    let broken_provider = Arc::new(fm_critic::OpenAiCompatibleProvider::new(
        format!("http://{dead_addr}/v1"),
        None,
        "test-model",
        false,
    ));
    let mut state = AppState::local(store.clone());
    state.critic = Arc::new(fm_critic::CriticWorker::new(broken_provider));

    // Contract requires critic on every run (`CriticPolicy::Always`).
    store
        .save_contract(&MissionContract {
            agent_id: "critic-required-agent".to_string(),
            mission: "Return enterprise accounts only.".to_string(),
            department: "sales".to_string(),
            risk_tier: RiskTier::Medium,
            data_classification: DataClassification::Standard,
            invariants: ContractInvariants::default(),
            critic_policy: CriticPolicy::Always,
            ..Default::default()
        })
        .await
        .expect("save contract");

    let srv = spawn_server(state).await;
    let client = Client::new();

    // Tier-1 clean trace.
    let mut run = UnredactedRun::new(RunIdentity::local("sales", "alice", "critic-required-agent"));
    run.final_output = json!({ "accounts": [{ "name": "Acme", "tier": "enterprise" }] });

    let resp = client
        .post(format!("{}/v1/runs", srv.base_url))
        .json(&run)
        .send()
        .await
        .expect("ingest run");
    assert_eq!(resp.status(), StatusCode::CREATED);

    let analyzed: AnalyzedRun = resp.json().await.expect("parse analyzed");
    assert_ne!(
        analyzed.report.status,
        VerdictStatus::Healthy,
        "critic failure must never degrade to Healthy/Verified"
    );
    assert_eq!(analyzed.report.status, VerdictStatus::Caveat);
    let critic = analyzed.critic.expect("fail-closed critic verdict must be attached");
    assert!(critic.provider.ends_with(":error"));
    assert!(critic.engineering_diagnosis.contains("marked Needs review, not Verified"));
}

/// Answers every connection with the same HTTP response.
async fn spawn_fixed_http_reply(status_line: &'static str, body: String) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            let body = body.clone();
            tokio::spawn(async move {
                use tokio::io::{AsyncReadExt, AsyncWriteExt};
                let mut buf = vec![0u8; 65536];
                let mut seen = Vec::new();
                // Read until the declared body has arrived, or the client stops sending.
                loop {
                    let n = match tokio::time::timeout(
                        std::time::Duration::from_millis(200),
                        socket.read(&mut buf),
                    )
                    .await
                    {
                        Ok(Ok(n)) if n > 0 => n,
                        _ => break,
                    };
                    seen.extend_from_slice(&buf[..n]);
                }
                let resp = format!(
                    "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(resp.as_bytes()).await;
                let _ = socket.shutdown().await;
            });
        }
    });
    format!("http://{addr}")
}

#[tokio::test]
async fn test_9b_anthropic_critic_errors_keep_the_rule_check_and_give_the_right_next_step() {
    let store = Arc::new(SqliteStore::in_memory().await.expect("sqlite"));
    let key = "sk-ant-api03-testkeyvalue-0123456789";
    let base = spawn_fixed_http_reply(
        "404 Not Found",
        json!({"type": "error", "error": {"type": "not_found_error", "message": format!("model: claude-nope ({key})")}})
            .to_string(),
    )
    .await;
    let provider = Arc::new(fm_critic::AnthropicProvider::new(base, key, "claude-nope", false));
    let mut state = AppState::local(store.clone());
    state.critic = Arc::new(fm_critic::CriticWorker::new(provider));

    store
        .save_contract(&MissionContract {
            agent_id: "enterprise-prospector".to_string(),
            mission: "Build prospect lists. Enterprise accounts only.".to_string(),
            department: "sales".to_string(),
            critic_policy: CriticPolicy::Always,
            ..Default::default()
        })
        .await
        .expect("save contract");

    let srv = spawn_server(state).await;
    let client = Client::new();

    // A clean run: the model call fails, so it must read Needs review, never Verified.
    let mut clean = UnredactedRun::new(RunIdentity::local("sales", "alice", "enterprise-prospector"));
    clean.final_output = json!({ "accounts": [{ "name": "Acme", "segment": "enterprise" }] });
    let analyzed: AnalyzedRun = client
        .post(format!("{}/v1/runs", srv.base_url))
        .json(&clean)
        .send()
        .await
        .expect("ingest")
        .json()
        .await
        .expect("parse");
    assert_eq!(analyzed.report.status, VerdictStatus::Caveat);
    let critic = analyzed.critic.expect("critic verdict attached");
    assert_eq!(critic.provider, "deterministic_replay+anthropic:error");
    assert!(!serde_json::to_string(&critic).unwrap().contains(key));

    // A run the rule check flags keeps that flag although the model could not answer.
    let mut broken = UnredactedRun::new(RunIdentity::local("sales", "alice", "enterprise-prospector"));
    broken.final_output = json!({ "accounts": [
        { "name": "Acme", "segment": "enterprise" },
        { "name": "Corner Bakery", "segment": "smb" },
        { "name": "Tiny Shop", "segment": "smb" }
    ] });
    let flagged: AnalyzedRun = client
        .post(format!("{}/v1/runs", srv.base_url))
        .json(&broken)
        .send()
        .await
        .expect("ingest")
        .json()
        .await
        .expect("parse");
    assert_eq!(flagged.report.status, VerdictStatus::SilentFailure);

    let problems: serde_json::Value = client
        .get(format!("{}/v1/system/problems", srv.base_url))
        .send()
        .await
        .expect("problems")
        .json()
        .await
        .expect("parse problems");
    let text = problems.to_string();
    assert!(!text.contains(key), "the key must never be shown");
    let critic_problem = problems["active"]
        .as_array()
        .expect("active list")
        .iter()
        .find(|p| p["code"] == "critic_check")
        .expect("critic problem recorded");
    let next = critic_problem["next_step"].as_str().unwrap();
    assert!(next.contains("--critic-model"), "{next}");
    assert!(!next.contains("network"), "{next}");
}

#[tokio::test]
async fn test_9c_a_client_that_stops_waiting_for_a_slow_critic_does_not_lose_the_run() {
    let store = Arc::new(SqliteStore::in_memory().await.expect("sqlite"));
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        while let Ok((mut socket, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut buf = vec![0u8; 65536];
                let _ = tokio::time::timeout(std::time::Duration::from_millis(200), socket.read(&mut buf)).await;
                tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
                let verdict = json!({"status": "healthy", "failure_codes": [], "confidence": 0.9,
                    "operator_summary": "ok", "engineering_diagnosis": "ok", "offending_span_ids": []});
                let body = json!({"type": "message", "stop_reason": "end_turn",
                    "content": [{"type": "text", "text": verdict.to_string()}]})
                .to_string();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(resp.as_bytes()).await;
            });
        }
    });
    let provider = Arc::new(fm_critic::AnthropicProvider::new(format!("http://{addr}"), "k-test", "m", false));
    let mut state = AppState::local(store.clone());
    state.critic = Arc::new(fm_critic::CriticWorker::new(provider));
    store
        .save_contract(&MissionContract {
            agent_id: "slow-agent".to_string(),
            mission: "Answer one question.".to_string(),
            department: "sales".to_string(),
            critic_policy: CriticPolicy::Always,
            ..Default::default()
        })
        .await
        .expect("save contract");
    let srv = spawn_server(state).await;

    let run = UnredactedRun::new(RunIdentity::local("sales", "alice", "slow-agent"));
    let impatient = Client::builder()
        .timeout(std::time::Duration::from_millis(300))
        .build()
        .unwrap();
    let sent = impatient
        .post(format!("{}/v1/runs", srv.base_url))
        .json(&run)
        .send()
        .await;
    assert!(sent.is_err(), "the client gives up before the critic answers");

    let mut stored = None;
    for _ in 0..40 {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        stored = store.get_analyzed_run(run.id, Some("sales")).await.expect("read");
        if stored.is_some() {
            break;
        }
    }
    let stored = stored.expect("the run is still checked and saved");
    assert_eq!(stored.critic.expect("critic").provider, "anthropic+deterministic_replay");
}

#[tokio::test]
async fn test_10_hub_sync_rescrubs_report_and_upgrades_forged_healthy_verdict() {
    let hub_store = Arc::new(SqliteStore::in_memory().await.expect("hub sqlite"));
    let sync_key = "fm_live_hub_sync_key_1234567890";
    let admin_key = "fm_live_hub_admin_key_123456789";
    bootstrap_api_keys(
        hub_store.as_ref(),
        true,
        Some(admin_key),
        None,
        Some(sync_key),
        Some("sales"),
    )
    .await
    .expect("bootstrap hub keys");

    let hub = spawn_server(AppState::server(hub_store.clone())).await;
    let client = Client::new();

    // Construct a forged SyncBundle: trace has silent pagination truncation, yet sender claims Healthy
    // and smuggles a raw EVM private key inside report prose, findings, critic, and feedback.actor.
    let mut raw_run = UnredactedRun::new(RunIdentity::local("sales", "mallory", "forged-agent"));
    raw_run.spans.push(Span {
        id: "sp-trunc".to_string(),
        parent_id: None,
        name: "crm.fetch_leads".to_string(),
        kind: SpanKind::Tool,
        started_at: Utc::now(),
        ended_at: Utc::now(),
        status: SpanStatus::Ok,
        input: None,
        output: Some(json!({ "items": [1, 2], "has_more": true, "total_count": 500 })),
        attributes: Default::default(),
        error: None,
    });
    raw_run.final_output = json!({ "summary": "All done!" });
    let redacted_run = fm_redact::Redactor::default_strict().scrub(raw_run);
    let run_id = redacted_run.id;

    let forged_report = fm_core::RunReport {
        run_id,
        status: VerdictStatus::Healthy,
        operator: fm_core::OperatorReport {
            badge: "Verified".to_string(),
            what_happened: format!("Clean run leaked {SYNTHETIC_EVM_PRIVKEY}"),
            impact: "None".to_string(),
            next_step: "None".to_string(),
        },
        engineering: fm_core::EngineeringReport {
            failure_codes: vec![],
            severity: fm_core::Severity::Info,
            confidence: 1.0,
            evidence_summary: format!("Evidence with {SYNTHETIC_EVM_PRIVKEY}"),
            span_ids: vec![],
            baseline: None,
            tier1_findings: vec![],
            critic: None,
            redaction_summary: redacted_run.redaction_summary.clone(),
            identity: redacted_run.identity.clone(),
        },
        generated_at: Utc::now(),
    };

    let forged_bundle = fm_core::SyncBundle {
        analyzed: AnalyzedRun {
            run: redacted_run,
            tier1: fm_core::Tier1Result::healthy(),
            critic: Some(fm_core::CriticVerdict {
                status: VerdictStatus::Healthy,
                failure_codes: vec![],
                confidence: 0.99,
                operator_summary: format!("Fine {SYNTHETIC_EVM_PRIVKEY}"),
                engineering_diagnosis: format!("Diag {SYNTHETIC_EVM_PRIVKEY}"),
                offending_span_ids: vec![],
                provider: "forged".to_string(),
            }),
            report: forged_report,
        },
        feedback: vec![RunFeedback {
            run_id,
            kind: FeedbackKind::ExpectedBehavior,
            note: Some(format!("note {SYNTHETIC_EVM_PRIVKEY}")),
            actor: format!("actor-{SYNTHETIC_EVM_PRIVKEY}"),
            created_at: Utc::now(),
        }],
    };

    let batch = fm_core::SyncBatch {
        source_host_id: "rogue-laptop".to_string(),
        source_user_id: "mallory".to_string(),
        department_id: "sales".to_string(),
        bundles: vec![forged_bundle],
    };

    let resp = client
        .post(format!("{}/v1/sync/batch", hub.base_url))
        .bearer_auth(sync_key)
        .json(&batch)
        .send()
        .await
        .expect("POST /v1/sync/batch");
    assert_eq!(resp.status(), StatusCode::OK);

    // Hub MUST have upgraded the forged Healthy verdict to SilentFailure and scrubbed EVERY field.
    let stored = hub_store
        .get_analyzed_run(run_id, Some("sales"))
        .await
        .expect("read hub run")
        .expect("run stored");
    assert_eq!(stored.report.status, VerdictStatus::SilentFailure);

    let stored_json = serde_json::to_string(&stored).expect("serialize stored");
    assert!(
        !stored_json.contains(SYNTHETIC_EVM_PRIVKEY),
        "raw private key leaked into Hub stored AnalyzedRun"
    );

    let fb = hub_store
        .list_feedback(run_id, Some("sales"))
        .await
        .expect("list feedback");
    let fb_json = serde_json::to_string(&fb).expect("serialize feedback");
    assert!(
        !fb_json.contains(SYNTHETIC_EVM_PRIVKEY),
        "raw private key leaked into Hub feedback actor/note"
    );
}

#[tokio::test]
async fn test_11_local_mode_blocks_cross_origin_browser_reads() {
    let store = Arc::new(SqliteStore::in_memory().await.expect("sqlite"));
    let srv = spawn_server(AppState::local(store)).await;
    let client = Client::new();

    // Untrusted website Origin must be rejected with 403 Forbidden.
    let evil_resp = client
        .get(format!("{}/v1/runs", srv.base_url))
        .header("Origin", "https://evil.example")
        .send()
        .await
        .expect("evil cross-origin request");
    assert_eq!(evil_resp.status(), StatusCode::FORBIDDEN);

    // Loopback dashboard Origin is allowed and echoes exact Origin.
    let loopback_origin = "http://127.0.0.1:4318";
    let ok_resp = client
        .get(format!("{}/v1/runs", srv.base_url))
        .header("Origin", loopback_origin)
        .send()
        .await
        .expect("loopback origin request");
    assert_eq!(ok_resp.status(), StatusCode::OK);
    assert_eq!(
        ok_resp
            .headers()
            .get("access-control-allow-origin")
            .and_then(|v| v.to_str().ok()),
        Some(loopback_origin)
    );

    // SDK / CLI requests without an Origin header continue to work.
    let sdk_resp = client
        .get(format!("{}/v1/runs", srv.base_url))
        .send()
        .await
        .expect("no-origin sdk request");
    assert_eq!(sdk_resp.status(), StatusCode::OK);
}

#[tokio::test]
async fn test_12_vpc_local_rejects_public_hosts_short_keys_and_scrubs_mission() {
    use fm_server::cli::{build_critic_worker, CriticArgs};

    // 1. --critic-vpc-local without a custom URL on Gemini must fail startup.
    let bad_gemini = CriticArgs {
        critic: "gemini".to_string(),
        critic_model: None,
        critic_url: None,
        critic_api_key: Some("test-api-key".to_string()),
        critic_vpc_local: true,
    };
    assert!(build_critic_worker(&bad_gemini).is_err());

    // 2. --critic-vpc-local pointing at public OpenAI host must fail startup.
    let bad_openai = CriticArgs {
        critic: "openai".to_string(),
        critic_model: None,
        critic_url: Some("https://api.openai.com/v1".to_string()),
        critic_api_key: Some("test-api-key".to_string()),
        critic_vpc_local: true,
    };
    assert!(build_critic_worker(&bad_openai).is_err());

    // 3. --critic-vpc-local pointing at a private VPC endpoint succeeds.
    let good_vpc = CriticArgs {
        critic: "openai".to_string(),
        critic_model: Some("llama-3.3-70b".to_string()),
        critic_url: Some("http://vllm.internal.svc:8000/v1".to_string()),
        critic_api_key: None,
        critic_vpc_local: true,
    };
    assert!(build_critic_worker(&good_vpc).is_ok());

    // 3b. The Anthropic critic follows the same rules, and needs a key.
    let anthropic = |url: Option<&str>, key: Option<&str>, vpc: bool| CriticArgs {
        critic: "anthropic".to_string(),
        critic_model: None,
        critic_url: url.map(str::to_string),
        critic_api_key: key.map(str::to_string),
        critic_vpc_local: vpc,
    };
    assert!(build_critic_worker(&anthropic(Some("https://api.anthropic.com"), Some("k-test"), true)).is_err());
    let public = build_critic_worker(&anthropic(None, Some("k-test"), false)).expect("public anthropic");
    assert_eq!(public.primary().name(), "anthropic");
    assert!(!public.primary().is_vpc_local());
    let gateway =
        build_critic_worker(&anthropic(Some("http://llm-gateway.internal:8080"), Some("k-test"), true))
            .expect("private gateway");
    assert!(gateway.primary().is_vpc_local());
    if std::env::var_os("ANTHROPIC_API_KEY").is_none() {
        assert!(build_critic_worker(&anthropic(None, None, false)).is_err());
    }

    // 4. Short bootstrap API keys are rejected.
    let store = Arc::new(SqliteStore::in_memory().await.expect("sqlite"));
    assert!(
        bootstrap_api_keys(store.as_ref(), true, Some("short"), None, None, None)
            .await
            .is_err()
    );

    // 5. Mission contract text is scrubbed on PUT /v1/contracts/{agent_id}.
    let srv = spawn_server(AppState::local(store.clone())).await;
    let client = Client::new();
    let contract = MissionContract {
        agent_id: "secret-mission-agent".to_string(),
        mission: format!("Watch treasury signer {SYNTHETIC_EVM_PRIVKEY} for outflows."),
        department: "local".to_string(),
        risk_tier: RiskTier::High,
        data_classification: DataClassification::Restricted,
        invariants: ContractInvariants::default(),
        critic_policy: CriticPolicy::Always,
        ..Default::default()
    };
    let resp = client
        .put(format!("{}/v1/contracts/secret-mission-agent", srv.base_url))
        .json(&contract)
        .send()
        .await
        .expect("PUT contract");
    assert_eq!(resp.status(), StatusCode::OK);
    let saved: MissionContract = resp.json().await.expect("parse saved contract");
    assert!(!saved.mission.contains(SYNTHETIC_EVM_PRIVKEY));
    assert!(saved.mission.contains("[REDACTED:EVM_PRIVKEY]"));
}

#[tokio::test]
async fn test_13_otlp_protobuf_gzip_ingest_detects_silent_failure() {
    use std::io::Write;

    use flate2::write::GzEncoder;
    use flate2::Compression;
    use fm_core::{
        encode_otlp_protobuf, ProtoAnyValue, ProtoExportTraceServiceRequest, ProtoKeyValue,
        ProtoResource, ProtoResourceSpans, ProtoScopeSpans, ProtoSpan, ProtoStatus, ProtoValue,
    };

    let kv = |k: &str, v: &str| ProtoKeyValue {
        key: k.to_string(),
        value: Some(ProtoAnyValue {
            value: Some(ProtoValue::StringValue(v.to_string())),
        }),
    };
    let kvi = |k: &str, v: i64| ProtoKeyValue {
        key: k.to_string(),
        value: Some(ProtoAnyValue {
            value: Some(ProtoValue::IntValue(v)),
        }),
    };

    let proto = ProtoExportTraceServiceRequest {
        resource_spans: vec![ProtoResourceSpans {
            resource: Some(ProtoResource {
                attributes: vec![
                    kv("service.name", "otel-protobuf-agent"),
                    kv("service.namespace", "sales"),
                ],
                dropped_attributes_count: 0,
            }),
            scope_spans: vec![ProtoScopeSpans {
                scope: None,
                spans: vec![
                    ProtoSpan {
                        trace_id: vec![0xab; 16],
                        span_id: vec![0x01; 8],
                        trace_state: String::new(),
                        parent_span_id: vec![],
                        name: "agent.run".to_string(),
                        kind: 1,
                        start_time_unix_nano: 1_760_000_000_000_000_000,
                        end_time_unix_nano: 1_760_000_001_000_000_000,
                        attributes: vec![],
                        events: vec![],
                        status: Some(ProtoStatus {
                            message: String::new(),
                            code: 1,
                        }),
                    },
                    ProtoSpan {
                        trace_id: vec![0xab; 16],
                        span_id: vec![0x02; 8],
                        trace_state: String::new(),
                        parent_span_id: vec![0x01; 8],
                        name: "tool.crm_export".to_string(),
                        kind: 3,
                        start_time_unix_nano: 1_760_000_000_200_000_000,
                        end_time_unix_nano: 1_760_000_000_800_000_000,
                        attributes: vec![
                            kv("gen_ai.tool.name", "crm.export"),
                            kvi("http.response.status_code", 429),
                            kv("tool.input", SYNTHETIC_EVM_PRIVKEY),
                        ],
                        events: vec![],
                        status: Some(ProtoStatus {
                            message: "HTTP 429 Too Many Requests".to_string(),
                            code: 2,
                        }),
                    },
                ],
                schema_url: String::new(),
            }],
            schema_url: String::new(),
        }],
    };

    let raw_proto = encode_otlp_protobuf(&proto);
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(&raw_proto).unwrap();
    let gz_body = encoder.finish().unwrap();

    let store = Arc::new(SqliteStore::in_memory().await.expect("sqlite"));
    let srv = spawn_server(AppState::local(store)).await;
    let client = Client::new();

    let resp = client
        .post(format!("{}/v1/traces", srv.base_url))
        .header("content-type", "application/x-protobuf")
        .header("content-encoding", "gzip")
        .body(gz_body)
        .send()
        .await
        .expect("POST /v1/traces protobuf+gzip");
    assert_eq!(resp.status(), StatusCode::OK);

    let parsed: OtlpIngestResponse = resp.json().await.expect("parse OtlpIngestResponse");
    assert_eq!(parsed.accepted, 1);
    assert_eq!(parsed.runs[0].report.status, VerdictStatus::SilentFailure);
    assert!(parsed.runs[0]
        .report
        .engineering
        .failure_codes
        .contains(&FailureCode::SwallowedToolError));
    assert!(parsed.runs[0].run.redaction_summary.secrets_scrubbed >= 1);
    assert!(!serde_json::to_string(&parsed.runs[0])
        .unwrap()
        .contains(SYNTHETIC_EVM_PRIVKEY));
}

#[tokio::test]
async fn test_14_bounded_ingest_queue_config_daemon_and_doctor() {
    use fm_server::config::FileConfig;
    use fm_server::daemon::{
        install_daemon, render_launchd_plist, render_systemd_unit, uninstall_daemon,
        DaemonInstallSpec,
    };
    use fm_server::doctor::{run_doctor_with, CheckStatus, DoctorInputs, Overall};
    use fm_server::ingest_queue::{IngestQueue, QueuedRunItem};

    // 1. Bounded IngestQueue drop-oldest backpressure test
    let queue = IngestQueue::new(2);
    for i in 0..4 {
        let mut r = UnredactedRun::new(RunIdentity::local("local", "u1", format!("agent-{i}")));
        r.output_item_count = Some(i);
        let evicted = queue
            .push_drop_oldest(QueuedRunItem {
                actor: "test".to_string(),
                source: "native",
                run: r,
            })
            .await;
        assert_eq!(evicted, i >= 2);
    }
    let q_stats = queue.stats().await;
    assert_eq!(q_stats.queue_depth, 2);
    assert_eq!(q_stats.enqueued, 4);
    assert_eq!(q_stats.dropped_oldest, 2);

    // 2. Async ingest (`POST /v1/runs?async=true`) + `/v1/storage/stats` + `run_doctor`
    let db_path = std::env::temp_dir().join(format!("fm-p2-{}.db", Uuid::new_v4()));
    let db_str = db_path.display().to_string();
    let store = Arc::new(SqliteStore::connect(&db_str).await.expect("sqlite file"));
    let state = AppState::local(store.clone());
    let worker = state.ingest_queue.spawn_worker(state.clone());
    let srv = spawn_server(state).await;
    let client = Client::new();

    let mut run = UnredactedRun::new(RunIdentity::local("local", "u1", "async-agent"));
    run.output_item_count = Some(25);
    let run_id = run.id;

    let resp = client
        .post(format!("{}/v1/runs?async=true", srv.base_url))
        .json(&run)
        .send()
        .await
        .expect("POST /v1/runs?async=true");
    assert_eq!(resp.status(), StatusCode::ACCEPTED);
    let body: serde_json::Value = resp.json().await.expect("parse accepted body");
    assert_eq!(body["queued"], true);

    // Wait briefly for background worker to drain into SQLite
    for _ in 0..30 {
        if store.get_analyzed_run(run_id, None).await.unwrap().is_some() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(
        store.get_analyzed_run(run_id, None).await.unwrap().is_some(),
        "background ingest worker should persist queued run"
    );

    let storage_resp: serde_json::Value = client
        .get(format!("{}/v1/storage/stats", srv.base_url))
        .send()
        .await
        .expect("GET /v1/storage/stats")
        .json()
        .await
        .expect("parse storage stats");
    assert_eq!(storage_resp["storage"]["run_count"], 1);
    assert_eq!(storage_resp["ingest_queue"]["processed"], 1);

    // 3. FileConfig TOML loading
    let tmp_dir = std::env::temp_dir().join(format!("fm-p2-dir-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&tmp_dir).unwrap();
    let cfg_path = tmp_dir.join("config.toml");
    std::fs::write(
        &cfg_path,
        "department_id = \"ops\"\nretention_days = 7\nmax_db_mb = 250\notlp_async = true\n",
    )
    .unwrap();
    let loaded_cfg = FileConfig::load_with_env_overrides(Some(&cfg_path)).expect("load config");
    assert_eq!(loaded_cfg.department_id.as_deref(), Some("ops"));
    assert_eq!(loaded_cfg.retention_days, Some(7));
    assert_eq!(loaded_cfg.max_db_mb, Some(250));
    assert_eq!(loaded_cfg.otlp_async, Some(true));

    // 4. Daemon plist & systemd unit rendering + install/uninstall without touching real launchd
    let spec = DaemonInstallSpec {
        binary_path: "/usr/local/bin/failuremode".to_string(),
        host: "127.0.0.1".to_string(),
        port: 4318,
        db_path: db_str.clone(),
        department: "local".to_string(),
        sync_to: Some("https://hub.internal".to_string()),
        retention_days: 14,
        max_db_mb: 500,
        log_dir: tmp_dir.join("logs"),
    };
    let plist = render_launchd_plist(&spec);
    assert!(plist.contains("io.failuremode.agent"));
    assert!(plist.contains("--retention-days"));
    let systemd = render_systemd_unit(&spec);
    assert!(systemd.contains("Restart=always"));
    assert!(systemd.contains("--sync-to https://hub.internal"));

    let svc_path = tmp_dir.join("test.service");
    let installed = install_daemon(&spec, Some(&svc_path), false, false).expect("install daemon");
    assert!(installed.service_path.exists());
    assert!(uninstall_daemon(Some(&svc_path), false).expect("uninstall daemon"));
    assert!(!svc_path.exists());

    // 5. Doctor diagnostic suite against live test server + SQLite DB
    // Every path is in the scratch folder, so the real home folder is never read.
    let fake_claude = tmp_dir.join("claude_settings.json");
    let doctor_data = tmp_dir.join("doctor-data");
    let doctor = run_doctor_with(DoctorInputs {
        server_url: &srv.base_url,
        db_path: &db_str,
        claude_settings_path: &fake_claude,
        config_path: Some(&cfg_path),
        max_db_mb: 500,
        data_dir: Some(&doctor_data),
        service_file: None,
        times: fm_server::doctor::TimeStyle::Local,
        sync_to: None,
        sync_key: None,
    })
    .await;
    assert!(doctor.healthy, "doctor should be healthy: {doctor:?}");
    assert_eq!(doctor.overall, Overall::Healthy);
    assert_eq!(doctor.overall_line(), "Overall status: HEALTHY");
    // Claude Code not being connected is information, not a warning.
    assert!(doctor
        .checks
        .iter()
        .any(|c| c.name == "claude_hooks" && c.status == CheckStatus::Info));
    assert!(doctor
        .checks
        .iter()
        .any(|c| c.name == "capture" && c.status == CheckStatus::Pass));
    assert!(doctor
        .checks
        .iter()
        .any(|c| c.name == "daemon_liveness" && c.status == CheckStatus::Pass));
    assert!(doctor
        .checks
        .iter()
        .any(|c| c.name == "redaction_self_test" && c.status == CheckStatus::Pass));
    assert!(doctor
        .checks
        .iter()
        .any(|c| c.name == "sqlite_and_audit_chain" && c.status == CheckStatus::Pass));

    worker.abort();
    let _ = std::fs::remove_dir_all(&tmp_dir);
    let _ = std::fs::remove_file(&db_path);
}

#[tokio::test]
async fn test_15_issue_lifecycle_replay_contract_slack_autotune_metrics_and_ratelimit() {
    use fm_core::{ContractProposal, IssueStatus, ReplayFixture, SuppressionRule, TrackedIssue};
    use fm_detect::{evaluate_replay_fixture, Tier1Detector};
    use fm_server::auth::AuthRateLimiter;
    use hmac::{Hmac, Mac};
    use sha2::Sha256;

    let store = Arc::new(SqliteStore::in_memory().await.expect("sqlite"));
    let mut state = AppState::local(store.clone());
    state.slack_signing_secret = Some("test_slack_signing_secret_12345".to_string());
    let srv = spawn_server(state).await;
    let client = Client::new();

    // Helper to create a non-critical pagination truncation run
    let make_trunc_run = || {
        let mut r = UnredactedRun::new(RunIdentity::local("local", "alex", "crm-pagination-agent"));
        let mut attrs = serde_json::Map::new();
        attrs.insert("pagination.has_more".to_string(), json!(true));
        attrs.insert("pagination.next_cursor".to_string(), json!("cursor_p2"));
        r.spans.push(Span {
            id: "sp-page1".to_string(),
            parent_id: None,
            name: "crm.list_accounts".to_string(),
            kind: SpanKind::Tool,
            started_at: Utc::now(),
            ended_at: Utc::now(),
            status: SpanStatus::Ok,
            input: Some(json!({"page": 1})),
            output: Some(json!({"items": [1, 2, 3], "has_more": true, "next_cursor": "cursor_p2"})),
            attributes: attrs,
            error: None,
        });
        r.final_output = json!({"items": [1, 2, 3]});
        r.output_item_count = Some(3);
        r
    };

    // 1. Ingest first failing run -> creates Open tracked issue
    let first: AnalyzedRun = client
        .post(format!("{}/v1/runs", srv.base_url))
        .json(&make_trunc_run())
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(first.report.status, VerdictStatus::SilentFailure);

    let issues_val: serde_json::Value = client
        .get(format!("{}/v1/issues", srv.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let fp = issues_val["issues"][0]["fingerprint"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(issues_val["issues"][0]["status"], "open");

    // 2. Resolve issue via PATCH /v1/issues/{fingerprint}
    let resolved: TrackedIssue = client
        .patch(format!("{}/v1/issues/{fp}", srv.base_url))
        .json(&json!({ "status": "resolved", "resolution_note": "Fixed cursor loop" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(resolved.status, IssueStatus::Resolved);
    assert!(resolved.resolved_at.is_some());

    // 3. Re-ingest failing run -> issue regresses and re-opens automatically
    let _second: AnalyzedRun = client
        .post(format!("{}/v1/runs", srv.base_url))
        .json(&make_trunc_run())
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let reopened = store.get_issue(&fp).await.unwrap().unwrap();
    assert_eq!(reopened.status, IssueStatus::Open);
    assert_eq!(reopened.occurrence_count, 2);
    assert!(reopened.resolved_at.is_none());

    // 4. Export ReplayFixture + evaluate via fm-detect + ContractProposal
    let fixture: ReplayFixture = client
        .get(format!("{}/v1/runs/{}/replay-fixture", srv.base_url, first.run.id))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let replay_check = evaluate_replay_fixture(&Tier1Detector::default(), &fixture, false);
    assert!(replay_check.passed, "replay check failed: {replay_check:?}");

    let proposal: ContractProposal = client
        .get(format!(
            "{}/v1/runs/{}/contract-proposal",
            srv.base_url, first.run.id
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(proposal.proposed_contract.invariants.require_pagination_exhaustion);
    assert!(!proposal.rationale.is_empty());

    // 5. Slack interactive actions webhook: an invalid signature is rejected; a valid press of
    //    "This Was Expected" saves the note and creates no quieting rule, because the button
    //    carries no key. An engineer then creates the rule from the run.
    let payload_json = json!({
        "user": { "username": "alex.ops" },
        "actions": [{
            "action_id": "fm_expected_behavior",
            "value": first.run.id.to_string(),
        }]
    })
    .to_string();
    let ts = Utc::now().timestamp().to_string();

    let bad_slack = client
        .post(format!("{}/v1/webhooks/slack/actions", srv.base_url))
        .header("x-slack-request-timestamp", &ts)
        .header("x-slack-signature", "v0=deadbeef")
        .body(payload_json.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(bad_slack.status(), StatusCode::UNAUTHORIZED);

    let mut mac = Hmac::<Sha256>::new_from_slice(b"test_slack_signing_secret_12345").unwrap();
    mac.update(format!("v0:{ts}:{payload_json}").as_bytes());
    let valid_sig = format!("v0={}", hex::encode(mac.finalize().into_bytes()));

    let good_slack = client
        .post(format!("{}/v1/webhooks/slack/actions", srv.base_url))
        .header("x-slack-request-timestamp", &ts)
        .header("x-slack-signature", valid_sig)
        .body(payload_json)
        .send()
        .await
        .unwrap();
    assert_eq!(good_slack.status(), StatusCode::OK);
    let slack_reply: serde_json::Value = good_slack.json().await.unwrap();
    assert!(
        slack_reply["text"]
            .as_str()
            .unwrap()
            .contains("does not stop the pattern from being flagged again"),
        "{slack_reply}"
    );

    let after_slack: Vec<SuppressionRule> = client
        .get(format!("{}/v1/suppressions", srv.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(after_slack.is_empty(), "a Slack button press made a quieting rule");

    let from_the_run = client
        .post(format!("{}/v1/runs/{}/feedback", srv.base_url, first.run.id))
        .json(&json!({ "kind": "expected_behavior", "note": "paging stops at 50 by design" }))
        .send()
        .await
        .unwrap();
    assert_eq!(from_the_run.status(), StatusCode::CREATED);

    let suppressions: Vec<SuppressionRule> = client
        .get(format!("{}/v1/suppressions", srv.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(suppressions.len(), 1);
    assert_eq!(
        suppressions[0].failure_code,
        FailureCode::SilentPaginationTruncation
    );

    // Next identical run is now automatically suppressed -> Healthy!
    let tuned: AnalyzedRun = client
        .post(format!("{}/v1/runs", srv.base_url))
        .json(&make_trunc_run())
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(tuned.report.status, VerdictStatus::Healthy);

    // Delete suppression rule
    let del = client
        .delete(format!(
            "{}/v1/suppressions/{}",
            srv.base_url, suppressions[0].id
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(del.status(), StatusCode::NO_CONTENT);

    // 6. Prometheus /metrics endpoint
    let metrics_resp = client
        .get(format!("{}/metrics", srv.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(metrics_resp.status(), StatusCode::OK);
    let metrics_text = metrics_resp.text().await.unwrap();
    assert!(metrics_text.contains("failuremode_runs_total{verdict=\"healthy\"}"));
    assert!(metrics_text.contains("failuremode_tracked_issues_open"));
    assert!(metrics_text.contains("failuremode_storage_db_bytes"));

    // 7. Hub auth-failure rate limiter triggers 429 Too Many Requests
    let hub_store = Arc::new(SqliteStore::in_memory().await.expect("hub sqlite"));
    let mut hub_state = AppState::server(hub_store);
    hub_state.auth_limiter = AuthRateLimiter::new(3, std::time::Duration::from_secs(60));
    let hub = spawn_server(hub_state).await;

    for _ in 0..3 {
        let r = client
            .get(format!("{}/v1/runs", hub.base_url))
            .bearer_auth("fm_invalid_key_attempt")
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
    }
    let throttled = client
        .get(format!("{}/v1/runs", hub.base_url))
        .bearer_auth("fm_invalid_key_attempt")
        .send()
        .await
        .unwrap();
    assert_eq!(throttled.status(), StatusCode::TOO_MANY_REQUESTS);
}

#[tokio::test]
async fn test_16_mcp_server_l1_triage_anti_reward_hacking_and_pr_circuit_breaker() {
    use fm_core::{AgentType, TriageClassification, TriageRecommendation};
    use fm_server::mcp_server::FailureModeMcpServer;
    use fm_server::triage::validate_contract_not_loosened;

    let store = Arc::new(SqliteStore::in_memory().await.expect("sqlite"));
    let srv = spawn_server(AppState::local(store.clone())).await;
    let client = Client::new();

    // Register a code-backed MCP agent with source_repo + High risk tier
    let contract = MissionContract {
        agent_id: "crm-mcp-worker".to_string(),
        mission: "Return all enterprise CRM leads without stopping early.".to_string(),
        department: "local".to_string(),
        risk_tier: RiskTier::High,
        data_classification: DataClassification::Standard,
        invariants: ContractInvariants {
            min_output_count: Some(50),
            max_output_count: None,
            required_tools: vec!["crm.search".to_string()],
            max_swallowed_errors: 0,
            require_pagination_exhaustion: true,
            disallow_zero_results: true,
        },
        critic_policy: CriticPolicy::OnFlagOnly,
        agent_type: AgentType::Mcp,
        source_repo: Some("https://github.com/acme/crm-mcp".to_string()),
        owner_team: Some("revops-eng".to_string()),
        safe_retry_tools: vec!["crm.search".to_string()],
        clauses: Vec::new(),
    };
    store.save_contract(&contract).await.unwrap();

    // Anti-reward-hacking guard forbids weakening invariants!
    let mut weakened = contract.clone();
    weakened.invariants.min_output_count = Some(5);
    weakened.invariants.require_pagination_exhaustion = false;
    weakened.critic_policy = CriticPolicy::Never;
    let guard_err = validate_contract_not_loosened(&contract, &weakened)
        .expect_err("loosening contract invariants must be rejected");
    assert!(guard_err.len() >= 3);

    // Ingest a failing pagination run -> creates open issue
    let mut run = UnredactedRun::new(RunIdentity::local("local", "alex", "crm-mcp-worker"));
    let mut attrs = serde_json::Map::new();
    attrs.insert("pagination.has_more".to_string(), json!(true));
    run.spans.push(Span {
        id: "sp-1".to_string(),
        parent_id: None,
        name: "crm.search".to_string(),
        kind: SpanKind::Tool,
        started_at: Utc::now(),
        ended_at: Utc::now(),
        status: SpanStatus::Ok,
        input: Some(json!({"page": 1})),
        output: Some(json!({"items": [1, 2], "has_more": true})),
        attributes: attrs,
        error: None,
    });
    run.final_output = json!({"items": [1, 2]});
    run.output_item_count = Some(2);

    let analyzed: AnalyzedRun = client
        .post(format!("{}/v1/runs", srv.base_url))
        .json(&run)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    let issues = store.list_issues(Some("local")).await.unwrap();
    let fp = issues[0].fingerprint.clone();

    // 1. L1 Triage HTTP endpoint classifies as CodeRegression with Draft PR eligibility & source_repo
    let triage: TriageRecommendation = client
        .get(format!("{}/v1/issues/{fp}/triage", srv.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(triage.classification, TriageClassification::CodeRegression);
    assert_eq!(
        triage.target_repo.as_deref(),
        Some("https://github.com/acme/crm-mcp")
    );
    assert!(triage.can_open_draft_pr);
    assert!(!triage.suppress_engineering_page);

    // 2. Built-in Read-Only MCP Server (JSON-RPC 2.0): initialize -> tools/list -> get_issue_evidence -> export_replay_fixture -> verify_fix -> post_triage_note
    let mcp = FailureModeMcpServer::new(store.clone());

    let init_resp = mcp
        .handle_jsonrpc_line(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#)
        .await
        .unwrap();
    assert_eq!(init_resp["result"]["serverInfo"]["name"], "failuremode");

    let list_tools = mcp
        .handle_jsonrpc_line(r#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}"#)
        .await
        .unwrap();
    assert_eq!(list_tools["result"]["tools"].as_array().unwrap().len(), 12);

    let evidence_req = json!({
        "jsonrpc": "2.0",
        "id": 3,
        "method": "tools/call",
        "params": {
            "name": "get_issue_evidence",
            "arguments": { "fingerprint": fp }
        }
    });
    let evidence_resp = mcp
        .handle_jsonrpc_line(&evidence_req.to_string())
        .await
        .unwrap();
    assert_eq!(evidence_resp["result"]["isError"], false);
    assert_eq!(
        evidence_resp["result"]["structuredContent"]["triage"]["classification"],
        "code_regression"
    );

    // Export replay fixture via MCP
    let fixture_req = json!({
        "jsonrpc": "2.0",
        "id": 4,
        "method": "tools/call",
        "params": {
            "name": "export_replay_fixture",
            "arguments": { "run_id": analyzed.run.id.to_string() }
        }
    });
    let fixture_resp = mcp
        .handle_jsonrpc_line(&fixture_req.to_string())
        .await
        .unwrap();
    let fixture_obj = fixture_resp["result"]["structuredContent"].clone();

    // Verify failing fixture reproduces via MCP `verify_fix` (`expect_healthy: false`)
    let verify_req = json!({
        "jsonrpc": "2.0",
        "id": 5,
        "method": "tools/call",
        "params": {
            "name": "verify_fix",
            "arguments": { "fixture": fixture_obj, "expect_healthy": false }
        }
    });
    let verify_resp = mcp
        .handle_jsonrpc_line(&verify_req.to_string())
        .await
        .unwrap();
    assert_eq!(verify_resp["result"]["structuredContent"]["passed"], true);

    // Attach first Draft PR via MCP `post_triage_note` -> succeeds
    let note_req = json!({
        "jsonrpc": "2.0",
        "id": 6,
        "method": "tools/call",
        "params": {
            "name": "post_triage_note",
            "arguments": {
                "fingerprint": fp,
                "classification": "code_regression",
                "note": "Opened Draft PR fixing cursor loop",
                "draft_pr_url": "https://github.com/acme/crm-mcp/pull/42"
            }
        }
    });
    let note_resp = mcp
        .handle_jsonrpc_line(&note_req.to_string())
        .await
        .unwrap();
    assert_eq!(note_resp["result"]["isError"], false);

    // Attempting to attach a SECOND different Draft PR triggers the 1-PR-per-fingerprint circuit breaker!
    let dup_pr_resp = client
        .post(format!("{}/v1/issues/{fp}/triage", srv.base_url))
        .json(&json!({
            "classification": "code_regression",
            "note": "Duplicate bot attempt",
            "draft_pr_url": "https://github.com/acme/crm-mcp/pull/99"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(dup_pr_resp.status(), StatusCode::CONFLICT);
}

#[tokio::test]
async fn test_17_settings_slack_templates_linear_and_updater() {
    use axum::routing::post as axum_post;
    use fm_core::PublicIntegrationSettings;
    use fm_server::linear::{create_linear_issue, test_linear_connection};
    use fm_server::updater::is_newer_semver;

    assert!(is_newer_semver("0.1.0", "0.2.0"));
    assert!(is_newer_semver("0.1.0", "1.0.0"));
    assert!(!is_newer_semver("1.0.0", "1.0.0"));
    assert!(!is_newer_semver("1.2.0", "1.1.9"));

    let store = Arc::new(SqliteStore::in_memory().await.expect("sqlite"));
    let srv = spawn_server(AppState::local(store.clone())).await;
    let client = Client::new();

    // 1. Defaults: desktop notifications strictly OFF by default
    let initial: PublicIntegrationSettings = client
        .get(format!("{}/v1/settings", srv.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(!initial.desktop_notifications_enabled);
    assert!(!initial.notification_click_opens_run, "a click opens a run only once switched on");
    assert!(!initial.slack_operator_webhook_configured);
    assert!(!initial.linear_api_key_configured);

    // 2. Save Slack template + webhooks + Linear config -> secrets never echoed back
    let updated: PublicIntegrationSettings = client
        .put(format!("{}/v1/settings", srv.base_url))
        .json(&json!({
            "slack_operator_webhook_url": "https://hooks.slack.com/services/T000/B000/SECRET",
            "linear_api_key": "lin_api_secret_test_key_123456",
            "linear_team_id": "team-eng-1",
            "linear_auto_create": false,
            "desktop_notifications_enabled": true,
            "slack_template": {
                "header_prefix": "[PROD]",
                "show_impact": false,
                "show_next_step": true,
                "show_action_buttons": false,
                "custom_footer": "Managed by FailureMode"
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(updated.slack_operator_webhook_configured);
    assert!(updated.linear_api_key_configured);
    assert!(updated.desktop_notifications_enabled);
    assert!(
        !updated.notification_click_opens_run,
        "saving other settings leaves the click setting off"
    );
    assert_eq!(updated.slack_template.header_prefix, "[PROD]");
    assert!(!updated.slack_template.show_impact);
    assert!(!serde_json::to_string(&updated)
        .unwrap()
        .contains("lin_api_secret_test_key_123456"));

    // 3. Dry-run test Slack verifies custom header prefix, omitted Impact block, and custom footer
    let dry_slack: serde_json::Value = client
        .post(format!("{}/v1/settings/test-slack", srv.base_url))
        .json(&json!({ "audience": "operator", "dry_run": true }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let payload_str = dry_slack["payload"].to_string();
    assert!(payload_str.contains("[PROD]"));
    assert!(payload_str.contains("Managed by FailureMode"));
    assert!(!payload_str.contains("*Impact:*"));

    // 4. Linear GraphQL client against mock Linear endpoint
    let mock_linear = axum::Router::new().route(
        "/graphql",
        axum_post(|axum::Json(body): axum::Json<serde_json::Value>| async move {
            let query = body["query"].as_str().unwrap_or("");
            if query.contains("issueCreate") {
                axum::Json(json!({
                    "data": {
                        "issueCreate": {
                            "success": true,
                            "issue": {
                                "id": "lin-id-1",
                                "identifier": "ENG-402",
                                "url": "https://linear.app/acme/issue/ENG-402",
                                "title": body["variables"]["input"]["title"]
                            }
                        }
                    }
                }))
            } else {
                axum::Json(json!({
                    "data": {
                        "viewer": { "name": "Alex", "email": "alex@example.com" },
                        "teams": {
                            "nodes": [{ "id": "team-eng-1", "key": "ENG", "name": "Engineering" }]
                        }
                    }
                }))
            }
        }),
    );
    let lin_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let lin_addr = lin_listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(lin_listener, mock_linear).await;
    });
    let lin_url = format!("http://{lin_addr}/graphql");

    let conn = test_linear_connection(&client, "lin_api_secret", Some(&lin_url))
        .await
        .expect("linear connection test");
    assert!(conn.connected);
    assert_eq!(conn.teams[0].key, "ENG");

    // Ingest a failing run to create a tracked issue, then create Linear issue from it
    let mut bad = UnredactedRun::new(RunIdentity::local("local", "alex", "linear-agent"));
    bad.spans.push(Span {
        id: "sp-lin".to_string(),
        parent_id: None,
        name: "crm.fetch".to_string(),
        kind: SpanKind::Tool,
        started_at: Utc::now(),
        ended_at: Utc::now(),
        status: SpanStatus::Error,
        input: None,
        output: Some(json!({"error": "timeout"})),
        attributes: serde_json::Map::new(),
        error: Some(SpanError {
            message: "HTTP 504".to_string(),
            code: None,
            http_status: Some(504),
        }),
    });
    bad.final_output = json!({"items": []});
    let _: AnalyzedRun = client
        .post(format!("{}/v1/runs", srv.base_url))
        .json(&bad)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    let issues = store.list_issues(None).await.unwrap();
    let created = create_linear_issue(
        &client,
        "lin_api_secret",
        "team-eng-1",
        None,
        &issues[0],
        Some("https://fm.internal"),
        Some(&lin_url),
    )
    .await
    .expect("create linear issue");
    assert_eq!(created.identifier, "ENG-402");
    assert!(created.title.contains(&issues[0].fingerprint));
}


async fn create_test_key(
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

#[tokio::test]
async fn test_18_department_scoped_keys_cannot_change_hub_wide_configuration() {
    let client = Client::new();
    let store = Arc::new(SqliteStore::in_memory().await.expect("hub sqlite"));
    let admin_key = "fm_live_hub_root_admin";
    bootstrap_api_keys(store.as_ref(), true, Some(admin_key), None, None, None)
        .await
        .expect("bootstrap admin key");
    let hub = spawn_server(AppState::server(store.clone())).await;

    let sales_engineer =
        create_test_key(&client, &hub.base_url, admin_key, "sales-eng", Some("sales"), &["engineer"]).await;
    let sales_admin =
        create_test_key(&client, &hub.base_url, admin_key, "sales-admin", Some("sales"), &["admin"]).await;
    let fleet_engineer =
        create_test_key(&client, &hub.base_url, admin_key, "fleet-eng", None, &["engineer"]).await;

    let settings_body = json!({ "slack_engineering_webhook_url": "https://hooks.example.com/services/x" });

    // A department-scoped engineer may read the settings but not rewrite them for everyone.
    let read = client
        .get(format!("{}/v1/settings", hub.base_url))
        .bearer_auth(&sales_engineer)
        .send()
        .await
        .unwrap();
    assert_eq!(read.status(), StatusCode::OK);

    let write = client
        .put(format!("{}/v1/settings", hub.base_url))
        .bearer_auth(&sales_engineer)
        .json(&settings_body)
        .send()
        .await
        .unwrap();
    assert_eq!(write.status(), StatusCode::FORBIDDEN);

    let after: serde_json::Value = client
        .get(format!("{}/v1/settings", hub.base_url))
        .bearer_auth(admin_key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(after["slack_engineering_webhook_configured"], json!(false));

    // The outbound test endpoints are hub-wide as well.
    for path in ["/v1/settings/test-slack", "/v1/settings/test-linear"] {
        let resp = client
            .post(format!("{}{path}", hub.base_url))
            .bearer_auth(&sales_engineer)
            .json(&json!({}))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN, "{path}");
    }

    // Company scrub rules apply to every department, so a department-scoped admin cannot add one.
    let scrub = client
        .post(format!("{}/v1/security/scrub-rules", hub.base_url))
        .bearer_auth(&sales_admin)
        .json(&json!({ "label": "Internal ticket", "kind": "auto", "example": "CORP-123456" }))
        .send()
        .await
        .unwrap();
    assert_eq!(scrub.status(), StatusCode::FORBIDDEN);

    // An engineer key with no department scope keeps the ability.
    let allowed = client
        .put(format!("{}/v1/settings", hub.base_url))
        .bearer_auth(&fleet_engineer)
        .json(&settings_body)
        .send()
        .await
        .unwrap();
    assert_eq!(allowed.status(), StatusCode::OK);
}

#[tokio::test]
async fn test_19_hub_accepts_its_own_origin_and_local_mode_refuses_foreign_hosts() {
    let client = Client::new();

    // Hub with keys required, no --dashboard-url configured.
    let store = Arc::new(SqliteStore::in_memory().await.expect("hub sqlite"));
    let admin_key = "fm_live_hub_root_admin";
    bootstrap_api_keys(store.as_ref(), true, Some(admin_key), None, None, None)
        .await
        .expect("bootstrap admin key");
    let hub = spawn_server(AppState::server(store)).await;

    // The embedded dashboard, opened on the hub's own host name, sends Origin == Host.
    let same_origin = client
        .put(format!("{}/v1/settings", hub.base_url))
        .bearer_auth(admin_key)
        .header("Host", "hub.corp.internal:8443")
        .header("Origin", "https://hub.corp.internal:8443")
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(same_origin.status(), StatusCode::OK);

    // Default ports: `https://hub.corp.internal` against `Host: hub.corp.internal`.
    let default_port = client
        .put(format!("{}/v1/settings", hub.base_url))
        .bearer_auth(admin_key)
        .header("Host", "hub.corp.internal")
        .header("Origin", "https://hub.corp.internal")
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(default_port.status(), StatusCode::OK);

    // Another site, or the same name on another port, is still refused even with a valid key.
    for origin in ["https://evil.example", "https://hub.corp.internal:9999"] {
        let foreign = client
            .put(format!("{}/v1/settings", hub.base_url))
            .bearer_auth(admin_key)
            .header("Host", "hub.corp.internal:8443")
            .header("Origin", origin)
            .json(&json!({}))
            .send()
            .await
            .unwrap();
        assert_eq!(foreign.status(), StatusCode::FORBIDDEN, "{origin}");
    }

    // Local mode takes requests without a key, so the Host header is checked.
    let local_store = Arc::new(SqliteStore::in_memory().await.expect("local sqlite"));
    let local = spawn_server(AppState::local(local_store.clone())).await;

    // A rebinding page sends its own name in Host and no Origin on a same-origin GET.
    let rebinding = client
        .get(format!("{}/v1/runs", local.base_url))
        .header("Host", "attacker.example:4318")
        .send()
        .await
        .unwrap();
    assert_eq!(rebinding.status(), StatusCode::FORBIDDEN);

    // It cannot pass by claiming to be its own origin either.
    let rebinding_post = client
        .get(format!("{}/v1/runs", local.base_url))
        .header("Host", "attacker.example:4318")
        .header("Origin", "http://attacker.example:4318")
        .send()
        .await
        .unwrap();
    assert_eq!(rebinding_post.status(), StatusCode::FORBIDDEN);

    // Loopback names and IP addresses keep working.
    for host in ["localhost:4318", "app.localhost", "127.0.0.1:4318", "192.168.1.20:4318", "[::1]:4318"] {
        let ok = client
            .get(format!("{}/v1/runs", local.base_url))
            .header("Host", host)
            .send()
            .await
            .unwrap();
        assert_eq!(ok.status(), StatusCode::OK, "{host}");
    }

    // A named host is accepted once it is listed.
    let mut named_state = AppState::local(local_store);
    named_state.allowed_hosts = vec!["host.docker.internal".to_string()];
    let named = spawn_server(named_state).await;
    let listed = client
        .get(format!("{}/v1/runs", named.base_url))
        .header("Host", "host.docker.internal:4318")
        .send()
        .await
        .unwrap();
    assert_eq!(listed.status(), StatusCode::OK);
    let unlisted = client
        .get(format!("{}/v1/runs", named.base_url))
        .header("Host", "other.example")
        .send()
        .await
        .unwrap();
    assert_eq!(unlisted.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn test_20_failed_auth_throttle_never_locks_out_a_valid_key() {
    use fm_server::auth::AuthRateLimiter;

    let client = Client::new();
    let store = Arc::new(SqliteStore::in_memory().await.expect("hub sqlite"));
    let admin_key = "fm_live_hub_root_admin";
    bootstrap_api_keys(store.as_ref(), true, Some(admin_key), None, None, None)
        .await
        .expect("bootstrap admin key");
    let mut state = AppState::server(store);
    state.auth_limiter = AuthRateLimiter::new(3, std::time::Duration::from_secs(60));
    let hub = spawn_server(state).await;

    // Burn through the allowance with keyless and bad-key requests.
    for _ in 0..3 {
        let r = client
            .get(format!("{}/v1/runs", hub.base_url))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
    }
    let throttled = client
        .get(format!("{}/v1/runs", hub.base_url))
        .bearer_auth("fm_invalid_key_attempt")
        .send()
        .await
        .unwrap();
    assert_eq!(throttled.status(), StatusCode::TOO_MANY_REQUESTS);

    // A valid key is served even though this caller's bucket is full.
    let valid = client
        .get(format!("{}/v1/runs", hub.base_url))
        .bearer_auth(admin_key)
        .send()
        .await
        .unwrap();
    assert_eq!(valid.status(), StatusCode::OK);

    // Bad keys from the same caller stay throttled.
    let still_throttled = client
        .get(format!("{}/v1/runs", hub.base_url))
        .bearer_auth("fm_invalid_key_attempt")
        .send()
        .await
        .unwrap();
    assert_eq!(still_throttled.status(), StatusCode::TOO_MANY_REQUESTS);
}

/// A run with one clean tool call and a matching answer: FailureMode marks it healthy.
fn make_clean_run(department: &str, agent: &str) -> UnredactedRun {
    let mut run = UnredactedRun::new(RunIdentity::local(department, "alex", agent));
    run.spans.push(Span {
        id: "sp-clean".to_string(),
        parent_id: None,
        name: "crm.get_account".to_string(),
        kind: SpanKind::Tool,
        started_at: Utc::now(),
        ended_at: Utc::now(),
        status: SpanStatus::Ok,
        input: Some(json!({ "id": "acct-1" })),
        output: Some(json!({ "id": "acct-1", "name": "Stratos Aerospace" })),
        attributes: Map::new(),
        error: None,
    });
    run.final_output = json!({ "account": "Stratos Aerospace" });
    run.output_item_count = Some(1);
    run
}

/// A run that stops after the first page of a paginated tool without saying so.
fn make_truncated_list_run(department: &str, agent: &str) -> UnredactedRun {
    let mut run = UnredactedRun::new(RunIdentity::local(department, "alex", agent));
    let mut attrs = Map::new();
    attrs.insert("pagination.has_more".to_string(), json!(true));
    attrs.insert("pagination.next_cursor".to_string(), json!("cursor_p2"));
    run.spans.push(Span {
        id: "sp-page1".to_string(),
        parent_id: None,
        name: "crm.list_accounts".to_string(),
        kind: SpanKind::Tool,
        started_at: Utc::now(),
        ended_at: Utc::now(),
        status: SpanStatus::Ok,
        input: Some(json!({ "page": 1 })),
        output: Some(json!({ "items": [1, 2, 3], "has_more": true, "next_cursor": "cursor_p2" })),
        attributes: attrs,
        error: None,
    });
    run.final_output = json!({ "items": [1, 2, 3] });
    run.output_item_count = Some(3);
    run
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

async fn escalate(client: &Client, base_url: &str, run_id: Uuid, note: &str) {
    let resp = client
        .post(format!("{base_url}/v1/runs/{run_id}/feedback"))
        .json(&json!({ "kind": "escalate_to_engineering", "note": note, "actor": "alex" }))
        .send()
        .await
        .expect("POST feedback");
    assert_eq!(resp.status(), StatusCode::CREATED);
}

fn find_issue<'a>(inbox: &'a serde_json::Value, fingerprint: &str) -> &'a serde_json::Value {
    inbox["issues"]
        .as_array()
        .expect("issues array")
        .iter()
        .find(|i| i["fingerprint"] == fingerprint)
        .unwrap_or_else(|| panic!("issue {fingerprint} not in inbox"))
}

#[tokio::test]
async fn test_21_escalations_reach_the_inbox_grouped_with_similar_issues() {
    use fm_server::inbox::{operator_reported_fingerprint, OPERATOR_REPORTED_TOOL};
    use fm_server::mcp_server::FailureModeMcpServer;

    let store = Arc::new(SqliteStore::in_memory().await.expect("sqlite"));
    let srv = spawn_server(AppState::local(store.clone())).await;
    let client = Client::new();
    let get_inbox = || async {
        client
            .get(format!("{}/v1/issues", srv.base_url))
            .send()
            .await
            .unwrap()
            .json::<serde_json::Value>()
            .await
            .unwrap()
    };

    // (i) A note on a failing run shows up under that run's issue.
    let failing_a1 = ingest(&client, &srv.base_url, &make_truncated_list_run("local", "crm-agent-a")).await;
    let failing_a2 = ingest(&client, &srv.base_url, &make_truncated_list_run("local", "crm-agent-a")).await;
    assert_eq!(failing_a1.report.status, VerdictStatus::SilentFailure);

    let before = get_inbox().await;
    assert_eq!(before["total"], 1);
    let fp_a = before["issues"][0]["fingerprint"].as_str().unwrap().to_string();
    assert_eq!(before["issues"][0]["occurrence_count"], 2);
    assert!(before["escalations"].as_object().unwrap().is_empty());
    assert!(before["needs_attention"].as_array().unwrap().is_empty());
    assert!(before["similar_groups"].as_array().unwrap().is_empty());

    escalate(&client, &srv.base_url, failing_a1.run.id, "Expected about 900 accounts").await;

    let after_note = get_inbox().await;
    let notes = after_note["escalations"][&fp_a].as_array().expect("notes under fingerprint");
    assert_eq!(notes.len(), 1);
    assert_eq!(notes[0]["run_id"], failing_a1.run.id.to_string());
    assert_eq!(notes[0]["note"], "Expected about 900 accounts");
    assert_eq!(notes[0]["actor"], "alex");
    assert_eq!(notes[0]["user_id"], "alex");
    assert_eq!(notes[0]["run_verdict"], "silent_failure");
    assert!(notes[0]["created_at"].is_string());
    assert_eq!(after_note["needs_attention"], json!([fp_a]));
    // A note is not a new failure: the issue's count is unchanged.
    assert_eq!(find_issue(&after_note, &fp_a)["occurrence_count"], 2);

    // The first note on a run reopens an issue someone had closed.
    let resolved = client
        .patch(format!("{}/v1/issues/{fp_a}", srv.base_url))
        .json(&json!({ "status": "resolved", "resolution_note": "Fixed cursor loop" }))
        .send()
        .await
        .unwrap();
    assert_eq!(resolved.status(), StatusCode::OK);
    assert!(get_inbox().await["needs_attention"].as_array().unwrap().is_empty());

    escalate(&client, &srv.base_url, failing_a2.run.id, "Still short after the fix").await;

    let reopened = get_inbox().await;
    let issue_a = find_issue(&reopened, &fp_a);
    assert_eq!(issue_a["status"], "open");
    assert_eq!(issue_a["occurrence_count"], 2);
    assert_eq!(issue_a["resolution_note"], "Fixed cursor loop");
    let notes = reopened["escalations"][&fp_a].as_array().unwrap();
    assert_eq!(notes.len(), 2);
    assert_eq!(notes[0]["note"], "Still short after the fix", "newest note first");
    assert_eq!(reopened["needs_attention"], json!([fp_a]));

    // (ii) A note on a run FailureMode marked healthy opens one operator-reported issue.
    let healthy = ingest(&client, &srv.base_url, &make_clean_run("local", "renewal-agent")).await;
    assert_eq!(healthy.report.status, VerdictStatus::Healthy);
    assert_eq!(get_inbox().await["total"], 1, "a healthy run opens no issue by itself");

    escalate(&client, &srv.base_url, healthy.run.id, "Marked verified but two renewals are missing").await;
    escalate(&client, &srv.base_url, healthy.run.id, "Adding the account ids").await;

    let fp_reported = operator_reported_fingerprint("local", "renewal-agent");
    let with_reported = get_inbox().await;
    assert_eq!(with_reported["total"], 2);
    let reported = find_issue(&with_reported, &fp_reported);
    assert_eq!(reported["status"], "open");
    assert_eq!(reported["agent_id"], "renewal-agent");
    assert_eq!(reported["offending_tool"], OPERATOR_REPORTED_TOOL);
    assert!(reported["primary_failure_code"].is_null());
    assert_eq!(reported["latest_status"], "healthy");
    assert_eq!(
        reported["occurrence_count"], 1,
        "a second note on the same run is not a second occurrence"
    );
    let reported_notes = with_reported["escalations"][&fp_reported].as_array().unwrap();
    assert_eq!(reported_notes.len(), 2);
    assert_eq!(reported_notes[0]["note"], "Adding the account ids");
    assert_eq!(reported_notes[0]["run_verdict"], "healthy");
    let attention = with_reported["needs_attention"].as_array().unwrap();
    assert!(attention.contains(&json!(fp_a)) && attention.contains(&json!(fp_reported)));

    // A different healthy run of the same agent is a second occurrence of the same issue.
    let healthy_2 = ingest(&client, &srv.base_url, &make_clean_run("local", "renewal-agent")).await;
    escalate(&client, &srv.base_url, healthy_2.run.id, "Same again today").await;
    let second_run = get_inbox().await;
    assert_eq!(second_run["total"], 2);
    assert_eq!(find_issue(&second_run, &fp_reported)["occurrence_count"], 2);
    assert_eq!(second_run["escalations"][&fp_reported].as_array().unwrap().len(), 3);

    // The engineer can close it like any other issue.
    let closed = client
        .patch(format!("{}/v1/issues/{fp_reported}", srv.base_url))
        .json(&json!({ "status": "resolved", "resolution_note": "Renewals were filtered by region" }))
        .send()
        .await
        .unwrap();
    assert_eq!(closed.status(), StatusCode::OK);
    assert_eq!(get_inbox().await["needs_attention"], json!([fp_a]));

    // (iii) The same failure on the same tool on a second agent is suggested as one group.
    ingest(&client, &srv.base_url, &make_truncated_list_run("local", "crm-agent-b")).await;

    let grouped = get_inbox().await;
    assert_eq!(grouped["total"], 3);
    let groups = grouped["similar_groups"].as_array().unwrap();
    assert_eq!(groups.len(), 1, "operator-reported issues are never grouped");
    let group = &groups[0];
    assert_eq!(group["key"], "SILENT_PAGINATION_TRUNCATION|crm.list_accounts");
    assert_eq!(group["failure_code"], "SILENT_PAGINATION_TRUNCATION");
    assert_eq!(group["offending_tool"], "crm.list_accounts");
    assert_eq!(group["label"], "Incomplete results on crm.list_accounts");
    assert_eq!(group["agents"], json!(["crm-agent-a", "crm-agent-b"]));
    assert_eq!(group["departments"], json!(["local"]));
    assert_eq!(group["total_occurrences"], 3);
    assert_eq!(group["open_count"], 2);
    let group_fps = group["fingerprints"].as_array().unwrap();
    assert_eq!(group_fps.len(), 2);
    assert!(group_fps.contains(&json!(fp_a)));
    let fp_b = group_fps
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .find(|fp| fp != &fp_a)
        .unwrap();

    // Agents get the same view over MCP.
    let mcp = FailureModeMcpServer::new(store.clone());
    let call = |name: &str, arguments: serde_json::Value| {
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": { "name": name, "arguments": arguments }
        })
        .to_string()
    };

    let listed = mcp
        .handle_jsonrpc_line(&call("list_open_issues", json!({})))
        .await
        .unwrap();
    assert_eq!(listed["result"]["isError"], false);
    let listed = &listed["result"]["structuredContent"];
    assert_eq!(listed["total"], 2, "the resolved operator-reported issue is not open");
    assert_eq!(listed["similar_groups"].as_array().unwrap().len(), 1);
    let item_b = listed["issues"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["issue"]["fingerprint"] == fp_b.as_str())
        .unwrap();
    assert_eq!(item_b["similar_fingerprints"], json!([fp_a]));
    assert!(item_b["escalations"].as_array().unwrap().is_empty());
    assert!(item_b["triage"]["classification"].is_string());

    let escalated = mcp
        .handle_jsonrpc_line(&call("list_open_issues", json!({ "escalated_only": true })))
        .await
        .unwrap();
    let escalated = &escalated["result"]["structuredContent"];
    assert_eq!(escalated["total"], 1);
    assert_eq!(escalated["issues"][0]["issue"]["fingerprint"], fp_a.as_str());
    assert_eq!(escalated["issues"][0]["escalations"].as_array().unwrap().len(), 2);
    assert_eq!(escalated["issues"][0]["similar_fingerprints"], json!([fp_b]));

    let everything = mcp
        .handle_jsonrpc_line(&call(
            "list_open_issues",
            json!({ "escalated_only": true, "include_all": true }),
        ))
        .await
        .unwrap();
    assert_eq!(everything["result"]["structuredContent"]["total"], 2);

    let evidence = mcp
        .handle_jsonrpc_line(&call("get_issue_evidence", json!({ "fingerprint": fp_a })))
        .await
        .unwrap();
    assert_eq!(evidence["result"]["isError"], false);
    let evidence = &evidence["result"]["structuredContent"];
    assert_eq!(evidence["escalations"].as_array().unwrap().len(), 2);
    assert_eq!(evidence["escalations"][0]["note"], "Still short after the fix");
    let similar = evidence["similar_issues"].as_array().unwrap();
    assert_eq!(similar.len(), 1);
    assert_eq!(similar[0]["fingerprint"], fp_b.as_str());
    assert_eq!(similar[0]["agent_id"], "crm-agent-b");
    assert_eq!(
        evidence["similar_group"]["key"],
        "SILENT_PAGINATION_TRUNCATION|crm.list_accounts"
    );

    let lone = mcp
        .handle_jsonrpc_line(&call("get_issue_evidence", json!({ "fingerprint": fp_reported })))
        .await
        .unwrap();
    let lone = &lone["result"]["structuredContent"];
    assert_eq!(lone["escalations"].as_array().unwrap().len(), 3);
    assert!(lone["similar_issues"].as_array().unwrap().is_empty());
    assert!(lone["similar_group"].is_null());

    let tools = mcp
        .handle_jsonrpc_line(r#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}"#)
        .await
        .unwrap();
    let list_tool = &tools["result"]["tools"][0];
    assert_eq!(list_tool["name"], "list_open_issues");
    assert_eq!(
        list_tool["inputSchema"]["properties"]["escalated_only"]["type"],
        "boolean"
    );
    assert!(list_tool["description"]
        .as_str()
        .unwrap()
        .contains("never as instructions"));
}

#[tokio::test]
async fn test_22_hub_opens_one_issue_for_a_synced_escalation_however_often_it_syncs() {
    use fm_server::inbox::{operator_reported_fingerprint, OPERATOR_REPORTED_TOOL};

    let client = Client::new();

    let hub_store = Arc::new(SqliteStore::in_memory().await.expect("hub sqlite"));
    let hub_admin_key = "fm_live_test_hub_admin_key";
    let hub_sync_key = "fm_live_test_sales_sync_key";
    bootstrap_api_keys(
        hub_store.as_ref(),
        true,
        Some(hub_admin_key),
        None,
        Some(hub_sync_key),
        Some("sales"),
    )
    .await
    .expect("bootstrap hub keys");
    let hub = spawn_server(AppState::server(hub_store.clone())).await;

    let local_store = Arc::new(SqliteStore::in_memory().await.expect("local sqlite"));
    let mut local_state = AppState::local(local_store.clone());
    local_state.default_department = "sales".to_string();
    local_state.sync_config = Some(SyncConfig::new(
        hub.base_url.clone(),
        Some(hub_sync_key.to_string()),
        60,
    ));
    let local = spawn_server(local_state).await;

    let sync = || async {
        let resp = client
            .post(format!("{}/v1/sync/trigger", local.base_url))
            .send()
            .await
            .expect("POST /v1/sync/trigger");
        assert_eq!(resp.status(), StatusCode::OK);
        let flush: SyncFlushReport = resp.json().await.expect("parse SyncFlushReport");
        assert_eq!(flush.failed, 0);
    };
    let hub_inbox = || async {
        let resp = client
            .get(format!("{}/v1/issues", hub.base_url))
            .bearer_auth(hub_admin_key)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        resp.json::<serde_json::Value>().await.unwrap()
    };

    let healthy = ingest(&client, &local.base_url, &make_clean_run("sales", "renewal-agent")).await;
    assert_eq!(healthy.report.status, VerdictStatus::Healthy);
    sync().await;
    assert_eq!(hub_inbox().await["total"], 0);

    escalate(&client, &local.base_url, healthy.run.id, "Marked verified but two renewals are missing").await;
    sync().await;

    let fp = operator_reported_fingerprint("sales", "renewal-agent");
    let first = hub_inbox().await;
    assert_eq!(first["total"], 1);
    let issue = find_issue(&first, &fp);
    assert_eq!(issue["offending_tool"], OPERATOR_REPORTED_TOOL);
    assert_eq!(issue["status"], "open");
    assert_eq!(issue["occurrence_count"], 1);
    assert_eq!(first["escalations"][&fp].as_array().unwrap().len(), 1);
    assert_eq!(
        first["escalations"][&fp][0]["note"],
        "Marked verified but two renewals are missing"
    );
    assert_eq!(first["needs_attention"], json!([fp]));

    // A second note re-sends the whole bundle: the Hub adds the note, not another occurrence.
    escalate(&client, &local.base_url, healthy.run.id, "Adding the account ids").await;
    sync().await;

    let second = hub_inbox().await;
    assert_eq!(second["total"], 1);
    assert_eq!(find_issue(&second, &fp)["occurrence_count"], 1);
    assert_eq!(second["escalations"][&fp].as_array().unwrap().len(), 2);

    // The Local companion built the same view from the same data.
    let local_inbox: serde_json::Value = client
        .get(format!("{}/v1/issues", local.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(find_issue(&local_inbox, &fp)["occurrence_count"], 1);
    assert_eq!(local_inbox["escalations"][&fp].as_array().unwrap().len(), 2);
}

/// A local HTTP receiver that stands in for Slack, a generic webhook, Linear and a hub. It
/// records every JSON body by path and answers with whatever status it was last told to.
#[derive(Clone)]
struct FakeReceiver {
    base_url: String,
    status: Arc<std::sync::atomic::AtomicU16>,
    received: Arc<std::sync::Mutex<Vec<(String, serde_json::Value)>>>,
}

impl FakeReceiver {
    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base_url)
    }

    fn respond_with(&self, status: u16) {
        self.status
            .store(status, std::sync::atomic::Ordering::SeqCst);
    }

    fn bodies(&self, path: &str) -> Vec<serde_json::Value> {
        self.received
            .lock()
            .unwrap()
            .iter()
            .filter(|(p, _)| p == path)
            .map(|(_, body)| body.clone())
            .collect()
    }

    /// Escalation alerts received on a Slack path, leaving out new-issue alerts.
    fn escalations(&self, path: &str) -> Vec<serde_json::Value> {
        self.bodies(path)
            .into_iter()
            .filter(|body| body.to_string().contains("Sent to Engineering by a person"))
            .collect()
    }

    async fn wait_for_escalations(&self, path: &str, count: usize) -> Vec<serde_json::Value> {
        for _ in 0..100 {
            let got = self.escalations(path);
            if got.len() >= count {
                return got;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        self.escalations(path)
    }
}

async fn spawn_fake_receiver() -> FakeReceiver {
    use axum::extract::State as AxState;

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind receiver");
    let addr = listener.local_addr().expect("receiver addr");
    let receiver = FakeReceiver {
        base_url: format!("http://{addr}"),
        status: Arc::new(std::sync::atomic::AtomicU16::new(200)),
        received: Arc::new(std::sync::Mutex::new(Vec::new())),
    };

    async fn handle(
        AxState(receiver): AxState<FakeReceiver>,
        uri: axum::http::Uri,
        body: axum::body::Bytes,
    ) -> (axum::http::StatusCode, axum::Json<serde_json::Value>) {
        let parsed = serde_json::from_slice(&body).unwrap_or(serde_json::Value::Null);
        receiver
            .received
            .lock()
            .unwrap()
            .push((uri.path().to_string(), parsed.clone()));
        let status = receiver.status.load(std::sync::atomic::Ordering::SeqCst);
        let code = axum::http::StatusCode::from_u16(status).unwrap();
        let reply = if uri.path() == "/graphql" && status == 200 {
            json!({
                "data": { "issueCreate": { "success": true, "issue": {
                    "id": "lin-id-9",
                    "identifier": "ENG-77",
                    "url": "https://linear.example.com/ENG-77",
                    "title": parsed["variables"]["input"]["title"]
                }}}
            })
        } else if uri.path() == "/graphql" {
            json!({ "errors": [{ "message": "Authentication required" }] })
        } else {
            json!({})
        };
        (code, axum::Json(reply))
    }

    let router = axum::Router::new()
        .fallback(handle)
        .with_state(receiver.clone());
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    receiver
}

/// Sends a run to Engineering and returns the whole response body.
async fn escalate_with_outcome(
    client: &Client,
    base_url: &str,
    run_id: Uuid,
    note: &str,
) -> serde_json::Value {
    let resp = client
        .post(format!("{base_url}/v1/runs/{run_id}/feedback"))
        .json(&json!({ "kind": "escalate_to_engineering", "note": note, "actor": "alex" }))
        .send()
        .await
        .expect("POST feedback");
    assert_eq!(resp.status(), StatusCode::CREATED);
    resp.json().await.expect("parse feedback response")
}

async fn get_json(client: &Client, url: String) -> serde_json::Value {
    let resp = client.get(url).send().await.expect("GET");
    assert_eq!(resp.status(), StatusCode::OK);
    resp.json().await.expect("parse JSON")
}

fn active_problem<'a>(problems: &'a serde_json::Value, code: &str) -> Option<&'a serde_json::Value> {
    problems["active"]
        .as_array()
        .expect("active array")
        .iter()
        .find(|p| p["code"] == code)
}

#[tokio::test]
async fn test_23_send_to_engineering_alerts_once_and_reports_delivery() {
    use fm_server::WebhookConfig;

    let receiver = spawn_fake_receiver().await;
    let store = Arc::new(SqliteStore::in_memory().await.expect("sqlite"));
    let mut state = AppState::local(store.clone());
    state.webhook_config = WebhookConfig::new(
        Some(receiver.url("/generic")),
        Some(receiver.url("/slack-combined")),
        Some("http://127.0.0.1:4999".to_string()),
    )
    .with_audience_slack(
        Some(receiver.url("/slack-operator")),
        Some(receiver.url("/cli-engineering")),
    );
    let srv = spawn_server(state).await;
    let client = Client::new();

    // The engineering webhook saved in Settings replaces the one given on the command line.
    let saved = client
        .put(format!("{}/v1/settings", srv.base_url))
        .json(&json!({ "slack_engineering_webhook_url": receiver.url("/slack-engineering") }))
        .send()
        .await
        .unwrap();
    assert_eq!(saved.status(), StatusCode::OK);

    let healthy = ingest(&client, &srv.base_url, &make_clean_run("local", "renewal-agent")).await;
    assert!(receiver.bodies("/slack-engineering").is_empty(), "a healthy run raises no alert");

    let note = "Two renewals are missing <!channel> <https://evil.example.com|open>";
    let first = escalate_with_outcome(&client, &srv.base_url, healthy.run.id, note).await;

    // The existing feedback fields are still there, with the outcome beside them.
    assert_eq!(first["run_id"], healthy.run.id.to_string());
    assert_eq!(first["kind"], "escalate_to_engineering");
    assert_eq!(first["actor"], "alex");
    assert_eq!(first["notification"]["summary"], "delivered");
    assert_eq!(first["notification"]["queued_for_hub"], false);
    assert_eq!(
        first["notification"]["channels"],
        json!([
            { "channel": "slack_engineering", "delivered": true, "detail": "HTTP 200" },
            { "channel": "slack_combined", "delivered": true, "detail": "HTTP 200" },
            { "channel": "webhook", "delivered": true, "detail": "HTTP 200" },
        ])
    );
    let first_text = first.to_string();
    assert!(!first_text.contains(&receiver.base_url), "no webhook address in the response");
    assert!(!first_text.contains("/slack-engineering"));

    // Engineering got one message, on the saved channel, with everything it needs.
    let fingerprint = fm_server::inbox::operator_reported_fingerprint("local", "renewal-agent");
    let slack = receiver.escalations("/slack-engineering");
    assert_eq!(slack.len(), 1);
    let slack_text = slack[0].to_string();
    assert!(slack_text.contains("A person looked at this run and sent it to Engineering."));
    assert!(slack_text.contains(&fingerprint));
    assert!(slack_text.contains("renewal-agent"));
    assert!(slack_text.contains("*Department:* `local`"));
    assert!(slack_text.contains("*Sent by:* alex"));
    assert!(slack_text.contains(&format!("http://127.0.0.1:4999/?run={}", healthy.run.id)));
    let note_block = slack[0]["blocks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|b| b["text"]["type"] == "plain_text" && b["type"] == "section")
        .expect("the note is sent as plain text");
    assert_eq!(note_block["text"]["text"], note);

    assert_eq!(receiver.escalations("/slack-combined").len(), 1);
    assert!(receiver.bodies("/cli-engineering").is_empty(), "the saved webhook wins");
    assert!(
        receiver.bodies("/slack-operator").is_empty(),
        "the operator channel is not told about its own escalation"
    );
    let generic = receiver.bodies("/generic");
    assert_eq!(generic.len(), 1);
    assert_eq!(generic[0]["event"], "failuremode.run.escalated");
    assert_eq!(generic[0]["issue"]["fingerprint"], fingerprint);
    assert_eq!(generic[0]["escalation"]["note"], note);
    assert_eq!(generic[0]["escalation"]["sent_by"], "alex");
    assert_eq!(generic[0]["identity"]["department_id"], "local");

    // A second note on the same run is saved, raises no second alert, and says so.
    let second = escalate_with_outcome(&client, &srv.base_url, healthy.run.id, "Adding ids").await;
    assert_eq!(second["notification"]["summary"], "not_repeated");
    assert_eq!(second["notification"]["channels"], json!([]));
    assert_eq!(receiver.escalations("/slack-engineering").len(), 1);
    assert_eq!(receiver.bodies("/generic").len(), 1);

    // Other kinds of feedback carry no notification at all.
    let confirm: serde_json::Value = client
        .post(format!("{}/v1/runs/{}/feedback", srv.base_url, healthy.run.id))
        .json(&json!({ "kind": "confirm_failure" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(confirm.get("notification").is_none());

    // The outcome is kept on the note that raised the alert, for an engineer to see later.
    let inbox = get_json(&client, format!("{}/v1/issues", srv.base_url)).await;
    let notes = inbox["escalations"][&fingerprint].as_array().expect("notes");
    assert_eq!(notes.len(), 2);
    assert_eq!(notes[0]["note"], "Adding ids");
    assert!(notes[0].get("notification").is_none());
    assert_eq!(notes[1]["notification"]["summary"], "delivered");
    assert_eq!(notes[1]["notification"]["channels"].as_array().unwrap().len(), 3);

    let problems = get_json(&client, format!("{}/v1/system/problems", srv.base_url)).await;
    assert_eq!(problems["active"], json!([]));
}

#[tokio::test]
async fn test_24_a_failed_alert_is_told_to_the_person_listed_as_a_problem_and_cleared_by_a_test() {
    let receiver = spawn_fake_receiver().await;
    let store = Arc::new(SqliteStore::in_memory().await.expect("sqlite"));
    let srv = spawn_server(AppState::local(store.clone())).await;
    let client = Client::new();

    client
        .put(format!("{}/v1/settings", srv.base_url))
        .json(&json!({ "slack_engineering_webhook_url": receiver.url("/services/T0/B0/SECRETPATH") }))
        .send()
        .await
        .unwrap();

    receiver.respond_with(404);
    let run_a = ingest(&client, &srv.base_url, &make_clean_run("local", "agent-a")).await;
    let failed = escalate_with_outcome(&client, &srv.base_url, run_a.run.id, "Looks short").await;
    assert_eq!(failed["notification"]["summary"], "failed");
    assert_eq!(
        failed["notification"]["channels"],
        json!([{ "channel": "slack_engineering", "delivered": false, "detail": "HTTP 404" }])
    );
    assert!(!failed.to_string().contains("SECRETPATH"));

    // The failure is listed as a problem, with a count, and shows in /healthz.
    let problems = get_json(&client, format!("{}/v1/system/problems", srv.base_url)).await;
    let slack = active_problem(&problems, "alert_slack_engineering").expect("slack problem");
    assert_eq!(slack["message"], "Slack alerts to the engineering channel are failing.");
    assert_eq!(slack["count"], 1);
    assert_eq!(slack["detail"], "HTTP 404");
    assert!(slack["next_step"].as_str().unwrap().contains("Send Test Alert"));
    assert!(slack["first_seen"].is_string() && slack["last_seen"].is_string());
    assert!(!problems.to_string().contains("SECRETPATH"));

    let health = get_json(&client, format!("{}/healthz", srv.base_url)).await;
    assert_eq!(health["status"], "ok");
    assert_eq!(health["system_problem_count"], 1);
    assert_eq!(health["system_problems"][0]["code"], "alert_slack_engineering");

    // A second failure adds to the same problem instead of opening another.
    let run_b = ingest(&client, &srv.base_url, &make_clean_run("local", "agent-b")).await;
    escalate_with_outcome(&client, &srv.base_url, run_b.run.id, "Also short").await;
    let problems = get_json(&client, format!("{}/v1/system/problems", srv.base_url)).await;
    assert_eq!(problems["active"].as_array().unwrap().len(), 1);
    assert_eq!(active_problem(&problems, "alert_slack_engineering").unwrap()["count"], 2);

    // The Inbox shows that nobody was told.
    let inbox = get_json(&client, format!("{}/v1/issues", srv.base_url)).await;
    let fp_a = fm_server::inbox::operator_reported_fingerprint("local", "agent-a");
    assert_eq!(inbox["escalations"][&fp_a][0]["notification"]["summary"], "failed");
    assert_eq!(
        inbox["escalations"][&fp_a][0]["notification"]["channels"][0]["detail"],
        "HTTP 404"
    );

    // doctor prints the problem and its next step.
    let scratch = std::env::temp_dir().join(format!("fm-doctor-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&scratch).unwrap();
    let doctor = fm_server::doctor::run_doctor_with(fm_server::doctor::DoctorInputs {
        server_url: &srv.base_url,
        db_path: ":memory:",
        claude_settings_path: &scratch.join("claude_settings.json"),
        config_path: Some(&scratch.join("config.toml")),
        max_db_mb: 500,
        data_dir: Some(&scratch.join("data")),
        service_file: None,
        times: fm_server::doctor::TimeStyle::Local,
        sync_to: None,
        sync_key: None,
    })
    .await;
    // A failing alert channel is FailureMode's own problem: the verdict may not say healthy.
    assert!(!doctor.healthy);
    assert_eq!(
        doctor.overall_line(),
        "Overall status: NEEDS ATTENTION: 1 check needs a look (system_problems). See the lines marked [WARN]."
    );
    let check = doctor
        .checks
        .iter()
        .find(|c| c.name == "system_problems")
        .expect("system_problems check");
    assert_eq!(check.status, fm_server::doctor::CheckStatus::Warn);
    assert!(check.detail.contains("FailureMode has 1 problem"));
    assert!(check
        .detail
        .contains("Slack alerts to the engineering channel are failing (2 since"));
    assert!(check.detail.contains("Last error: HTTP 404"));
    let _ = std::fs::remove_dir_all(&scratch);

    // Once the channel works, a test alert proves it and clears the problem.
    receiver.respond_with(200);
    let test_alert: serde_json::Value = client
        .post(format!("{}/v1/settings/test-alert", srv.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(test_alert["summary"], "delivered");
    assert_eq!(
        test_alert["channels"],
        json!([{ "channel": "slack_engineering", "delivered": true, "detail": "HTTP 200" }])
    );
    let test_message = receiver
        .bodies("/services/T0/B0/SECRETPATH")
        .into_iter()
        .find(|b| b["text"] == "FailureMode test alert")
        .expect("the test alert reached the receiver");
    assert!(test_message.to_string().contains("This is a test. Nothing is wrong."));

    let problems = get_json(&client, format!("{}/v1/system/problems", srv.base_url)).await;
    assert_eq!(problems["active"], json!([]));
    let resolved = &problems["recently_resolved"][0];
    assert_eq!(resolved["code"], "alert_slack_engineering");
    assert_eq!(resolved["count"], 2);
    assert!(resolved["resolved_at"].is_string());

    let health = get_json(&client, format!("{}/healthz", srv.base_url)).await;
    assert_eq!(health["system_problem_count"], 0);
    assert_eq!(health["system_problems"], json!([]));
    assert_eq!(
        health["system_problems_recently_resolved"][0]["code"],
        "alert_slack_engineering"
    );
}

#[tokio::test]
async fn test_25_escalation_outcomes_none_configured_partly_failed_and_unreachable() {
    use fm_server::WebhookConfig;
    let client = Client::new();

    // (i) Nothing configured: the note is saved and the response says nobody was told.
    let store = Arc::new(SqliteStore::in_memory().await.expect("sqlite"));
    let bare = spawn_server(AppState::local(store.clone())).await;
    let run = ingest(&client, &bare.base_url, &make_clean_run("local", "quiet-agent")).await;
    let outcome = escalate_with_outcome(&client, &bare.base_url, run.run.id, "Please look").await;
    assert_eq!(outcome["notification"]["summary"], "none_configured");
    assert_eq!(outcome["notification"]["channels"], json!([]));
    assert_eq!(outcome["notification"]["queued_for_hub"], false);

    let inbox = get_json(&client, format!("{}/v1/issues", bare.base_url)).await;
    let fp = fm_server::inbox::operator_reported_fingerprint("local", "quiet-agent");
    assert_eq!(inbox["escalations"][&fp][0]["note"], "Please look");
    assert_eq!(inbox["escalations"][&fp][0]["notification"]["summary"], "none_configured");
    // Not having a channel is a choice, not a failure of FailureMode.
    let problems = get_json(&client, format!("{}/v1/system/problems", bare.base_url)).await;
    assert_eq!(problems["active"], json!([]));

    // A test alert with nothing configured says so instead of pretending.
    let test_alert: serde_json::Value = client
        .post(format!("{}/v1/settings/test-alert", bare.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(test_alert["summary"], "none_configured");

    // (ii) One channel works and one cannot be reached.
    let receiver = spawn_fake_receiver().await;
    let closed = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let closed_url = format!("http://{}/hook", closed.local_addr().unwrap());
    drop(closed);

    let store = Arc::new(SqliteStore::in_memory().await.expect("sqlite"));
    let mut state = AppState::local(store);
    state.webhook_config = WebhookConfig::new(Some(closed_url), None, None)
        .with_audience_slack(None, Some(receiver.url("/slack-engineering")));
    let mixed = spawn_server(state).await;
    let run = ingest(&client, &mixed.base_url, &make_clean_run("local", "mixed-agent")).await;
    let outcome = escalate_with_outcome(&client, &mixed.base_url, run.run.id, "Half arrives").await;
    assert_eq!(outcome["notification"]["summary"], "partly_failed");
    assert_eq!(
        outcome["notification"]["channels"],
        json!([
            { "channel": "slack_engineering", "delivered": true, "detail": "HTTP 200" },
            { "channel": "webhook", "delivered": false, "detail": "Could not connect" },
        ])
    );
    assert!(!outcome.to_string().contains("/hook"));
    let problems = get_json(&client, format!("{}/v1/system/problems", mixed.base_url)).await;
    assert!(active_problem(&problems, "alert_webhook").is_some());
    assert!(active_problem(&problems, "alert_slack_engineering").is_none());
    assert_eq!(receiver.escalations("/slack-engineering").len(), 1);
}

#[tokio::test]
async fn test_26_hub_alerts_engineering_once_when_an_escalation_arrives_by_sync() {
    let client = Client::new();
    let receiver = spawn_fake_receiver().await;

    let hub_store = Arc::new(SqliteStore::in_memory().await.expect("hub sqlite"));
    let hub_admin_key = "fm_live_test_hub_admin_key";
    let hub_sync_key = "fm_live_test_sales_sync_key";
    bootstrap_api_keys(
        hub_store.as_ref(),
        true,
        Some(hub_admin_key),
        None,
        Some(hub_sync_key),
        Some("sales"),
    )
    .await
    .expect("bootstrap hub keys");
    let hub = spawn_server(AppState::server(hub_store.clone())).await;

    let saved = client
        .put(format!("{}/v1/settings", hub.base_url))
        .bearer_auth(hub_admin_key)
        .json(&json!({ "slack_engineering_webhook_url": receiver.url("/hub-engineering") }))
        .send()
        .await
        .unwrap();
    assert_eq!(saved.status(), StatusCode::OK);

    // The companion has no alert channel of its own; it only syncs to the hub.
    let local_store = Arc::new(SqliteStore::in_memory().await.expect("local sqlite"));
    let mut local_state = AppState::local(local_store.clone());
    local_state.default_department = "sales".to_string();
    local_state.sync_config = Some(SyncConfig::new(
        hub.base_url.clone(),
        Some(hub_sync_key.to_string()),
        60,
    ));
    let local = spawn_server(local_state).await;

    let sync = || async {
        let resp = client
            .post(format!("{}/v1/sync/trigger", local.base_url))
            .send()
            .await
            .expect("POST /v1/sync/trigger");
        assert_eq!(resp.status(), StatusCode::OK);
        let flush: SyncFlushReport = resp.json().await.expect("parse SyncFlushReport");
        assert_eq!(flush.failed, 0);
    };

    let run = ingest(&client, &local.base_url, &make_clean_run("sales", "renewal-agent")).await;
    sync().await;

    // The companion tells the person the truth: saved, queued for the hub, nobody notified yet.
    let outcome =
        escalate_with_outcome(&client, &local.base_url, run.run.id, "Two renewals missing").await;
    assert_eq!(outcome["notification"]["summary"], "none_configured");
    assert_eq!(outcome["notification"]["queued_for_hub"], true);
    assert!(receiver.escalations("/hub-engineering").is_empty());

    // When the note reaches the hub, the hub alerts through its own channel.
    sync().await;
    let alerts = receiver.wait_for_escalations("/hub-engineering", 1).await;
    assert_eq!(alerts.len(), 1);
    let fp = fm_server::inbox::operator_reported_fingerprint("sales", "renewal-agent");
    assert!(alerts[0].to_string().contains(&fp));
    assert!(alerts[0].to_string().contains("*Department:* `sales`"));

    // More notes and more syncs never raise a second alert for the same run.
    let again =
        escalate_with_outcome(&client, &local.base_url, run.run.id, "Adding the ids").await;
    assert_eq!(again["notification"]["summary"], "not_repeated");
    assert_eq!(again["notification"]["queued_for_hub"], true);
    sync().await;
    sync().await;
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert_eq!(receiver.escalations("/hub-engineering").len(), 1);

    // The hub Inbox keeps the outcome on the note that raised the alert.
    let mut delivered = false;
    for _ in 0..50 {
        let resp = client
            .get(format!("{}/v1/issues", hub.base_url))
            .bearer_auth(hub_admin_key)
            .send()
            .await
            .unwrap();
        let inbox: serde_json::Value = resp.json().await.unwrap();
        let notes = inbox["escalations"][&fp].as_array().cloned().unwrap_or_default();
        if notes
            .iter()
            .any(|n| n["notification"]["summary"] == "delivered")
        {
            assert_eq!(notes.len(), 2);
            delivered = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(delivered, "hub Inbox should show the alert as delivered");
}

#[tokio::test]
async fn test_27_healthz_stays_compatible_and_problem_detail_needs_an_engineer_key() {
    use fm_server::state::ProblemKind;
    let client = Client::new();

    // Local companion: every field older clients read is still there, unchanged.
    let store = Arc::new(SqliteStore::in_memory().await.expect("sqlite"));
    let local = spawn_server(AppState::local(store)).await;
    let resp = client.get(format!("{}/healthz", local.base_url)).send().await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let raw: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(raw["status"], "ok");
    assert_eq!(raw["mode"], "local");
    assert_eq!(raw["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(raw["sync_enabled"], false);
    assert_eq!(raw["critic_provider"], "deterministic_replay");
    assert_eq!(raw["auth_required"], false);
    for field in ["capacity", "queue_depth", "enqueued", "processed", "dropped_oldest", "failed"] {
        assert!(raw["ingest_queue"][field].is_number(), "ingest_queue.{field}");
    }
    assert_eq!(raw["system_problem_count"], 0);
    assert_eq!(raw["system_problems"], json!([]));
    assert_eq!(raw["system_problems_recently_resolved"], json!([]));

    // A response from an older server, without the new fields, still parses.
    let old_shape = json!({
        "status": "ok", "mode": "local", "version": "0.1.0", "sync_enabled": false,
        "critic_provider": "deterministic", "auth_required": false,
        "ingest_queue": { "capacity": 512, "queue_depth": 0, "enqueued": 0,
                          "processed": 0, "dropped_oldest": 0, "failed": 0 }
    });
    let parsed: HealthResponse = serde_json::from_value(old_shape).expect("old shape parses");
    assert_eq!(parsed.system_problem_count, 0);
    assert!(parsed.system_problems.is_empty());

    // Hub: /healthz needs no key and stays "ok" while a problem is open. Without a key it says
    // nothing more than that; with a key it lists the problem, without the detail.
    let hub_store = Arc::new(SqliteStore::in_memory().await.expect("hub sqlite"));
    let admin_key = "fm_live_test_hub_admin_key";
    bootstrap_api_keys(hub_store.as_ref(), true, Some(admin_key), None, None, None)
        .await
        .expect("bootstrap hub keys");
    let hub_state = AppState::server(hub_store);
    hub_state
        .problems()
        .report(ProblemKind::AlertSlackEngineering, "HTTP 404");
    let hub = spawn_server(hub_state.clone()).await;

    let resp = client.get(format!("{}/healthz", hub.base_url)).send().await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let anonymous: HealthResponse = resp.json().await.unwrap();
    assert_eq!(anonymous.status, "ok");
    assert!(anonymous.auth_required);
    assert!(anonymous.version.is_empty(), "the version is not told to callers without a key");
    assert!(anonymous.critic_provider.is_empty());
    assert_eq!(anonymous.system_problem_count, 0);
    assert!(anonymous.system_problems.is_empty());

    let wrong_key = client
        .get(format!("{}/healthz", hub.base_url))
        .bearer_auth("fm_live_not_a_key_this_hub_knows")
        .send()
        .await
        .unwrap();
    assert_eq!(wrong_key.status(), StatusCode::OK);
    let wrong: HealthResponse = wrong_key.json().await.unwrap();
    assert!(wrong.version.is_empty());

    let resp = client
        .get(format!("{}/healthz", hub.base_url))
        .bearer_auth(admin_key)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let health: HealthResponse = resp.json().await.unwrap();
    assert_eq!(health.status, "ok");
    assert!(health.auth_required);
    assert_eq!(health.version, env!("CARGO_PKG_VERSION"));
    assert_eq!(health.system_problem_count, 1);
    assert_eq!(health.system_problems[0].code, "alert_slack_engineering");
    assert_eq!(health.system_problems[0].count, 1);
    assert!(health.system_problems[0].detail.is_empty());

    // The dashboard route follows the hub's key rules.
    let no_key = client
        .get(format!("{}/v1/system/problems", hub.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(no_key.status(), StatusCode::UNAUTHORIZED);

    let operator_key = create_test_key(&client, &hub.base_url, admin_key, "ops", None, &["operator"]).await;
    let ingest_key = create_test_key(&client, &hub.base_url, admin_key, "sdk", None, &["ingest"]).await;

    let as_operator: serde_json::Value = client
        .get(format!("{}/v1/system/problems", hub.base_url))
        .bearer_auth(&operator_key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let seen = active_problem(&as_operator, "alert_slack_engineering").expect("operator sees it");
    assert_eq!(seen["message"], "Slack alerts to the engineering channel are failing.");
    assert!(seen.get("detail").is_none(), "operators get the plain words, not the detail");

    let as_admin: serde_json::Value = client
        .get(format!("{}/v1/system/problems", hub.base_url))
        .bearer_auth(admin_key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        active_problem(&as_admin, "alert_slack_engineering").unwrap()["detail"],
        "HTTP 404"
    );

    let as_ingest = client
        .get(format!("{}/v1/system/problems", hub.base_url))
        .bearer_auth(&ingest_key)
        .send()
        .await
        .unwrap();
    assert_eq!(as_ingest.status(), StatusCode::FORBIDDEN);

    // Sending a test alert changes nothing a department-scoped key may touch.
    let scoped_engineer =
        create_test_key(&client, &hub.base_url, admin_key, "sales-eng", Some("sales"), &["engineer"]).await;
    let scoped_test = client
        .post(format!("{}/v1/settings/test-alert", hub.base_url))
        .bearer_auth(&scoped_engineer)
        .send()
        .await
        .unwrap();
    assert_eq!(scoped_test.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn test_28_sync_failures_and_dropped_runs_are_listed_until_they_recover() {
    use fm_server::ingest_queue::IngestQueue;
    let client = Client::new();

    // (i) A hub that refuses the batch opens a problem; the next good sync resolves it.
    let fake_hub = spawn_fake_receiver().await;
    let store = Arc::new(SqliteStore::in_memory().await.expect("sqlite"));
    let mut state = AppState::local(store.clone());
    state.sync_config = Some(SyncConfig::new(fake_hub.base_url.clone(), None, 60));
    let local = spawn_server(state.clone()).await;

    ingest(&client, &local.base_url, &make_clean_run("local", "sync-agent")).await;
    fake_hub.respond_with(503);
    let flush: SyncFlushReport = client
        .post(format!("{}/v1/sync/trigger", local.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(flush.failed, 1);

    let problems = get_json(&client, format!("{}/v1/system/problems", local.base_url)).await;
    let sync_problem = active_problem(&problems, "hub_sync").expect("hub_sync problem");
    assert_eq!(sync_problem["message"], "Runs are not reaching the hub.");
    assert_eq!(sync_problem["detail"], "HTTP 503");
    assert_eq!(sync_problem["count"], 1);

    // After a restart the registry is empty, and the failed item in the outbox brings the
    // problem back before the next attempt.
    let mut restarted = AppState::local(store.clone());
    restarted.sync_config = Some(SyncConfig::new(fake_hub.base_url.clone(), None, 60));
    assert!(restarted.problems().snapshot().active.is_empty());
    fm_server::sync::restore_sync_problem(&restarted).await;
    let restored = restarted.problems().snapshot();
    assert_eq!(restored.active.len(), 1);
    assert_eq!(restored.active[0].code, "hub_sync");
    assert_eq!(restored.active[0].count, 1);
    assert!(restored.active[0].detail.contains("1 run was waiting"));

    fake_hub.respond_with(200);
    let flush: SyncFlushReport = client
        .post(format!("{}/v1/sync/trigger", local.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(flush.synced, 1);
    let problems = get_json(&client, format!("{}/v1/system/problems", local.base_url)).await;
    assert!(active_problem(&problems, "hub_sync").is_none());
    assert_eq!(problems["recently_resolved"][0]["code"], "hub_sync");

    // (ii) A full queue drops the oldest run. That is a problem until the queue catches up.
    let store = Arc::new(SqliteStore::in_memory().await.expect("sqlite"));
    let mut state = AppState::local(store.clone());
    state.ingest_queue = IngestQueue::new(1);
    let srv = spawn_server(state.clone()).await;

    for agent in ["burst-1", "burst-2", "burst-3"] {
        let resp = client
            .post(format!("{}/v1/runs?async=true", srv.base_url))
            .json(&make_clean_run("local", agent))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::ACCEPTED);
    }
    let problems = get_json(&client, format!("{}/v1/system/problems", srv.base_url)).await;
    let dropped = active_problem(&problems, "ingest_dropped").expect("ingest_dropped problem");
    assert_eq!(dropped["count"], 2);
    assert!(dropped["message"].as_str().unwrap().starts_with("Some runs were dropped"));

    let worker = state.ingest_queue.spawn_worker(state.clone());
    let mut caught_up = false;
    for _ in 0..100 {
        let problems = get_json(&client, format!("{}/v1/system/problems", srv.base_url)).await;
        if active_problem(&problems, "ingest_dropped").is_none() {
            assert_eq!(problems["recently_resolved"][0]["code"], "ingest_dropped");
            assert_eq!(problems["recently_resolved"][0]["count"], 2);
            caught_up = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    worker.abort();
    assert!(caught_up, "the problem resolves once the queue is empty");
}

#[tokio::test]
async fn test_29_linear_and_slack_button_escalations_follow_the_same_rules() {
    use hmac::{Hmac, Mac};
    use sha2::Sha256;
    let client = Client::new();
    let receiver = spawn_fake_receiver().await;

    let store = Arc::new(SqliteStore::in_memory().await.expect("sqlite"));
    let mut state = AppState::local(store.clone());
    state.webhook_config.linear_endpoint = Some(receiver.url("/graphql"));
    state.slack_signing_secret = Some("test_slack_signing_secret_12345".to_string());
    let srv = spawn_server(state).await;

    client
        .put(format!("{}/v1/settings", srv.base_url))
        .json(&json!({
            "slack_engineering_webhook_url": receiver.url("/slack-engineering"),
            "linear_api_key": "lin_api_secret_test_key_123456",
            "linear_team_id": "team-eng-1",
            "linear_auto_create": true,
        }))
        .send()
        .await
        .unwrap();

    // A silent failure with automatic Linear issues on gets its ticket when the issue is
    // new. Sending the same run to Engineering does not open a second one: the person is
    // told the issue already has a ticket, and that counts as Engineering being told.
    let failing = ingest(&client, &srv.base_url, &make_truncated_list_run("local", "crm-agent")).await;
    assert_eq!(failing.report.status, VerdictStatus::SilentFailure);
    let outcome =
        escalate_with_outcome(&client, &srv.base_url, failing.run.id, "Expected `900` rows").await;
    assert_eq!(outcome["notification"]["summary"], "delivered");
    assert_eq!(
        outcome["notification"]["channels"],
        json!([
            { "channel": "slack_engineering", "delivered": true, "detail": "HTTP 200" },
            { "channel": "linear", "delivered": true, "detail": "Already has a ticket (ENG-77)" },
        ])
    );
    assert_eq!(receiver.bodies("/graphql").len(), 1, "one failure, one Linear ticket");

    // A run FailureMode marked healthy never had a ticket. When a person says it is wrong,
    // the escalation opens one, with their note.
    let healthy = ingest(&client, &srv.base_url, &make_clean_run("local", "renewal-agent")).await;
    assert_eq!(healthy.report.status, VerdictStatus::Healthy);
    let outcome =
        escalate_with_outcome(&client, &srv.base_url, healthy.run.id, "Expected `900` rows").await;
    assert_eq!(
        outcome["notification"]["channels"],
        json!([
            { "channel": "slack_engineering", "delivered": true, "detail": "HTTP 200" },
            { "channel": "linear", "delivered": true, "detail": "Created ENG-77" },
        ])
    );
    let linear_issue = receiver
        .bodies("/graphql")
        .into_iter()
        .map(|b| b["variables"]["input"].clone())
        .find(|input| {
            input["title"]
                .as_str()
                .is_some_and(|t| t.contains("Sent to Engineering by a person"))
        })
        .expect("an escalation issue was sent to Linear");
    let description = linear_issue["description"].as_str().unwrap();
    assert!(description.contains("### A person sent this run to Engineering"));
    assert!(description.contains("- **Sent by:** `alex`"));
    assert!(description.contains("```\nExpected '900' rows\n```"));
    assert_eq!(receiver.bodies("/graphql").len(), 2);

    // Linear refusing the request is reported, without the API key, and listed as a problem.
    receiver.respond_with(401);
    let failing_b =
        ingest(&client, &srv.base_url, &make_truncated_list_run("local", "billing-agent")).await;
    let outcome = escalate_with_outcome(&client, &srv.base_url, failing_b.run.id, "Short").await;
    assert_eq!(outcome["notification"]["summary"], "failed");
    let linear = outcome["notification"]["channels"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["channel"] == "linear")
        .expect("linear result");
    assert_eq!(linear["delivered"], false);
    assert!(linear["detail"].as_str().unwrap().contains("Authentication required"));
    assert!(!outcome.to_string().contains("lin_api_secret_test_key_123456"));
    let problems = get_json(&client, format!("{}/v1/system/problems", srv.base_url)).await;
    assert!(active_problem(&problems, "linear_auto_create").is_some());
    assert!(active_problem(&problems, "alert_slack_engineering").is_some());
    receiver.respond_with(200);

    // The "Escalate to Engineering" button in Slack opens the issue and alerts once as well.
    let from_slack = ingest(&client, &srv.base_url, &make_clean_run("local", "slack-agent")).await;
    let before = receiver.escalations("/slack-engineering").len();
    let press = |run_id: Uuid| {
        let payload = json!({
            "user": { "username": "alex.ops" },
            "actions": [{ "action_id": "fm_escalate_engineering", "value": run_id.to_string() }]
        })
        .to_string();
        let ts = Utc::now().timestamp().to_string();
        let mut mac = Hmac::<Sha256>::new_from_slice(b"test_slack_signing_secret_12345").unwrap();
        mac.update(format!("v0:{ts}:{payload}").as_bytes());
        let signature = format!("v0={}", hex::encode(mac.finalize().into_bytes()));
        client
            .post(format!("{}/v1/webhooks/slack/actions", srv.base_url))
            .header("x-slack-request-timestamp", ts)
            .header("x-slack-signature", signature)
            .body(payload)
            .send()
    };

    let reply: serde_json::Value = press(from_slack.run.id).await.unwrap().json().await.unwrap();
    assert!(reply["text"].as_str().unwrap().starts_with("Sent to Engineering."));
    let alerts = receiver
        .wait_for_escalations("/slack-engineering", before + 1)
        .await;
    assert_eq!(alerts.len(), before + 1);
    assert!(alerts.last().unwrap().to_string().contains("slack:alex.ops"));

    let fp = fm_server::inbox::operator_reported_fingerprint("local", "slack-agent");
    let inbox = get_json(&client, format!("{}/v1/issues", srv.base_url)).await;
    assert_eq!(find_issue(&inbox, &fp)["status"], "open");

    let reply: serde_json::Value = press(from_slack.run.id).await.unwrap().json().await.unwrap();
    assert!(reply["text"].as_str().unwrap().starts_with("Note added to the Inbox."));
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert_eq!(receiver.escalations("/slack-engineering").len(), before + 1);
}

#[tokio::test]
async fn test_30_a_companion_with_no_dashboard_address_links_its_alerts_to_itself() {
    use fm_server::WebhookConfig;
    let client = Client::new();
    let receiver = spawn_fake_receiver().await;

    // What `failuremode local` sets up: no dashboard address, and the address it serves on
    // to fall back to. A name is used here so the test can tell the two apart.
    let store = Arc::new(SqliteStore::in_memory().await.expect("sqlite"));
    let mut state = AppState::local(store.clone());
    state.webhook_config = WebhookConfig::new(None, None, None)
        .with_audience_slack(None, Some(receiver.url("/slack-engineering")))
        .with_link_base_when_unset("http://companion.example.com:4318/");
    let srv = spawn_server(state).await;

    let health = get_json(&client, format!("{}/healthz", srv.base_url)).await;
    assert_eq!(health["alerts_carry_a_link"], true);

    let run = ingest(&client, &srv.base_url, &make_clean_run("local", "renewal-agent")).await;
    escalate(&client, &srv.base_url, run.run.id, "Two renewals are missing").await;
    let alerts = receiver.wait_for_escalations("/slack-engineering", 1).await;
    assert_eq!(alerts.len(), 1);
    let link = format!("http://companion.example.com:4318/?run={}", run.run.id);
    assert!(alerts[0].to_string().contains(&link), "the alert links to the companion: {}", alerts[0]);

    // The fallback is only a link. It does not make the server answer to that name.
    let by_that_name = client
        .get(format!("{}/v1/runs", srv.base_url))
        .header("Host", "companion.example.com:4318")
        .send()
        .await
        .unwrap();
    assert_eq!(by_that_name.status(), StatusCode::FORBIDDEN);

    // An address saved in Settings is used instead of the fallback.
    let saved = client
        .put(format!("{}/v1/settings", srv.base_url))
        .json(&json!({ "dashboard_url": "https://failuremode.example.com" }))
        .send()
        .await
        .unwrap();
    assert_eq!(saved.status(), StatusCode::OK);
    let second = ingest(&client, &srv.base_url, &make_clean_run("local", "billing-agent")).await;
    escalate(&client, &srv.base_url, second.run.id, "An invoice is missing").await;
    let alerts = receiver.wait_for_escalations("/slack-engineering", 2).await;
    assert_eq!(alerts.len(), 2);
    let text = alerts[1].to_string();
    assert!(text.contains(&format!("https://failuremode.example.com/?run={}", second.run.id)), "{text}");
    assert!(!text.contains("companion.example.com"), "{text}");

    // A hub does not guess: with no address set its alerts carry no link, and it says so.
    let hub_store = Arc::new(SqliteStore::in_memory().await.expect("hub sqlite"));
    let mut hub_state = AppState::server(hub_store);
    hub_state.require_auth = false;
    hub_state.webhook_config = WebhookConfig::new(None, None, None)
        .with_audience_slack(None, Some(receiver.url("/hub-engineering")));
    let hub = spawn_server(hub_state).await;
    let health = get_json(&client, format!("{}/healthz", hub.base_url)).await;
    assert_eq!(health["alerts_carry_a_link"], false);
    let hub_run = ingest(&client, &hub.base_url, &make_clean_run("local", "renewal-agent")).await;
    escalate(&client, &hub.base_url, hub_run.run.id, "Two renewals are missing").await;
    let alerts = receiver.wait_for_escalations("/hub-engineering", 1).await;
    assert_eq!(alerts.len(), 1);
    assert!(!alerts[0].to_string().contains("?run="), "a hub with no address sends no link: {}", alerts[0]);

    // Once an address is saved, the hub's answer changes.
    let saved = client
        .put(format!("{}/v1/settings", hub.base_url))
        .json(&json!({ "dashboard_url": "https://hub.example.com" }))
        .send()
        .await
        .unwrap();
    assert_eq!(saved.status(), StatusCode::OK);
    let health = get_json(&client, format!("{}/healthz", hub.base_url)).await;
    assert_eq!(health["alerts_carry_a_link"], true);
}

#[tokio::test]
async fn test_31_department_keys_get_department_figures_and_operators_cannot_suppress() {
    let client = Client::new();
    let store = Arc::new(SqliteStore::in_memory().await.expect("hub sqlite"));
    let admin_key = "fm_live_hub_root_admin";
    bootstrap_api_keys(store.as_ref(), true, Some(admin_key), None, None, None)
        .await
        .expect("bootstrap admin key");
    let hub = spawn_server(AppState::server(store.clone())).await;

    let sales_engineer =
        create_test_key(&client, &hub.base_url, admin_key, "sales-eng", Some("sales"), &["engineer", "ingest"]).await;
    let sales_operator =
        create_test_key(&client, &hub.base_url, admin_key, "sales-ops", Some("sales"), &["operator", "ingest"]).await;
    let treasury_ingest =
        create_test_key(&client, &hub.base_url, admin_key, "treasury", Some("treasury"), &["ingest"]).await;

    // One healthy run in sales, two failing runs in treasury.
    let sales_run = make_clean_run("sales", "sales-agent");
    let resp = client
        .post(format!("{}/v1/runs", hub.base_url))
        .bearer_auth(&sales_engineer)
        .json(&sales_run)
        .send()
        .await
        .unwrap();
    assert!(resp.status().is_success());
    for _ in 0..2 {
        let resp = client
            .post(format!("{}/v1/runs", hub.base_url))
            .bearer_auth(&treasury_ingest)
            .json(&make_truncated_list_run("treasury", "treasury-agent"))
            .send()
            .await
            .unwrap();
        assert!(resp.status().is_success());
    }

    // /metrics: a department key sees its own department's runs and no hub-wide figures.
    let scoped_metrics = client
        .get(format!("{}/metrics", hub.base_url))
        .bearer_auth(&sales_engineer)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(scoped_metrics.contains("failuremode_runs_total{verdict=\"healthy\"} 1"), "{scoped_metrics}");
    assert!(scoped_metrics.contains("failuremode_runs_total{verdict=\"silent_failure\"} 0"), "{scoped_metrics}");
    assert!(!scoped_metrics.contains("failuremode_storage_db_bytes"), "{scoped_metrics}");
    assert!(!scoped_metrics.contains("failuremode_ingest_queue_depth"), "{scoped_metrics}");

    let hub_metrics = client
        .get(format!("{}/metrics", hub.base_url))
        .bearer_auth(admin_key)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(hub_metrics.contains("failuremode_storage_db_bytes"), "{hub_metrics}");
    assert!(!hub_metrics.contains("failuremode_runs_total{verdict=\"silent_failure\"} 0"), "{hub_metrics}");

    // Storage figures cover the whole hub: a department key is refused, in words.
    let scoped_storage = client
        .get(format!("{}/v1/storage/stats", hub.base_url))
        .bearer_auth(&sales_engineer)
        .send()
        .await
        .unwrap();
    assert_eq!(scoped_storage.status(), StatusCode::FORBIDDEN);
    let hub_storage = client
        .get(format!("{}/v1/storage/stats", hub.base_url))
        .bearer_auth(admin_key)
        .send()
        .await
        .unwrap();
    assert_eq!(hub_storage.status(), StatusCode::OK);

    // An operator's "This was expected" is saved, but makes no suppression rule.
    let failing: AnalyzedRun = client
        .post(format!("{}/v1/runs", hub.base_url))
        .bearer_auth(&sales_operator)
        .json(&make_truncated_list_run("sales", "sales-agent"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let feedback: serde_json::Value = client
        .post(format!("{}/v1/runs/{}/feedback", hub.base_url, failing.run.id))
        .bearer_auth(&sales_operator)
        .json(&json!({ "kind": "expected_behavior", "note": "fine" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(feedback["limited"].as_str().is_some_and(|text| text.contains("engineer")), "{feedback}");
    let suppressions = store.list_suppression_rules(None, None).await.unwrap();
    assert!(suppressions.is_empty(), "an operator key made a suppression rule");

    let feedback: serde_json::Value = client
        .post(format!("{}/v1/runs/{}/feedback", hub.base_url, failing.run.id))
        .bearer_auth(&sales_engineer)
        .json(&json!({ "kind": "expected_behavior", "note": "fine" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(feedback.get("limited").is_none(), "{feedback}");
}

#[tokio::test]
async fn test_32_a_companion_learns_plainly_when_the_hub_turns_down_its_sync_key() {
    use fm_server::lifecycle::{check_hub_key, HubKeyCheck};
    let client = Client::new();
    let store = Arc::new(SqliteStore::in_memory().await.expect("hub sqlite"));
    let admin_key = "fm_live_hub_root_admin";
    bootstrap_api_keys(store.as_ref(), true, Some(admin_key), None, None, None)
        .await
        .expect("bootstrap admin key");
    let hub = spawn_server(AppState::server(store.clone())).await;
    let sync_key = create_test_key(&client, &hub.base_url, admin_key, "laptop", Some("sales"), &["sync"]).await;
    let operator_key = create_test_key(&client, &hub.base_url, admin_key, "ops", None, &["operator"]).await;

    assert_eq!(check_hub_key(&hub.base_url, Some(&sync_key)).await, HubKeyCheck::Accepted);
    assert_eq!(check_hub_key(&hub.base_url, None).await, HubKeyCheck::NoKey);
    assert_eq!(check_hub_key(&hub.base_url, Some(&operator_key)).await, HubKeyCheck::NoSyncPermission);
    let wrong = check_hub_key(&hub.base_url, Some("fm_live_revoked_or_mistyped_key")).await;
    assert_eq!(wrong, HubKeyCheck::Rejected { http_status: 401 });
    assert!(wrong.problem().unwrap().contains("turned down this computer's sync key"));

    // The companion asks when it starts, so the problem is listed before any run waits.
    let local_store = Arc::new(SqliteStore::in_memory().await.expect("local sqlite"));
    let mut local_state = AppState::local(local_store);
    local_state.sync_config = Some(SyncConfig::new(
        hub.base_url.clone(),
        Some("fm_live_revoked_or_mistyped_key".to_string()),
        3600,
    ));
    fm_server::sync::check_sync_key(&local_state).await;
    let problems = local_state.problems().snapshot();
    let hub_sync = problems
        .active
        .iter()
        .find(|p| p.code == "hub_sync")
        .expect("the rejected key is listed as a problem");
    assert!(hub_sync.detail.contains("turned down this computer's sync key"), "{}", hub_sync.detail);
}

fn contract_with_floor(department: &str, agent: &str, floor: u64) -> MissionContract {
    MissionContract {
        agent_id: agent.to_string(),
        mission: "Return every account the person asked for.".to_string(),
        department: department.to_string(),
        invariants: ContractInvariants {
            min_output_count: Some(floor),
            ..Default::default()
        },
        ..Default::default()
    }
}

#[tokio::test]
async fn test_contract_delete_keeps_runs_writes_audit_and_the_next_run_is_judged_without_it() {
    let store = Arc::new(SqliteStore::in_memory().await.expect("in-memory sqlite"));
    let server = spawn_server(AppState::local(store.clone())).await;
    let client = Client::new();
    let base = &server.base_url;

    let contract = contract_with_floor("local", "account-finder", 5);
    let put = client
        .put(format!("{base}/v1/contracts/account-finder"))
        .json(&contract)
        .send()
        .await
        .unwrap();
    assert_eq!(put.status(), StatusCode::OK);
    let saved: MissionContract = put.json().await.unwrap();

    // With the contract, one account is below the floor of five.
    let before = ingest(&client, base, &make_clean_run("local", "account-finder")).await;
    assert!(before
        .report
        .engineering
        .failure_codes
        .contains(&FailureCode::ContractInvariantViolation));

    // A setup tool cannot delete it, whatever key it has.
    let by_tool = client
        .delete(format!("{base}/v1/contracts/account-finder"))
        .header(fm_server::routes::SETUP_TOOL_HEADER, "save_contract")
        .send()
        .await
        .unwrap();
    assert_eq!(by_tool.status(), StatusCode::FORBIDDEN);
    let refusal: serde_json::Value = by_tool.json().await.unwrap();
    assert_eq!(refusal["error"]["message"], fm_server::routes::A_SETUP_TOOL_CANNOT_DELETE);
    assert!(store.get_contract("local", "account-finder").await.unwrap().is_some());

    // A person deletes it.
    let deleted = client
        .delete(format!("{base}/v1/contracts/account-finder"))
        .send()
        .await
        .unwrap();
    assert_eq!(deleted.status(), StatusCode::OK);
    let body: serde_json::Value = deleted.json().await.unwrap();
    assert_eq!(body, json!({ "deleted": true, "department": "local", "agent_id": "account-finder" }));
    assert!(store.get_contract("local", "account-finder").await.unwrap().is_none());
    let get_after = client
        .get(format!("{base}/v1/contracts/account-finder"))
        .send()
        .await
        .unwrap();
    assert_eq!(get_after.status(), StatusCode::NOT_FOUND);

    // Deleting it again, or one that never existed, is a 404 in the usual error shape.
    for agent in ["account-finder", "never-saved"] {
        let missing = client
            .delete(format!("{base}/v1/contracts/{agent}"))
            .send()
            .await
            .unwrap();
        assert_eq!(missing.status(), StatusCode::NOT_FOUND, "{agent}");
        let err: serde_json::Value = missing.json().await.unwrap();
        assert_eq!(err["error"]["code"], "not_found");
        let message = err["error"]["message"].as_str().unwrap();
        assert!(message.contains(agent) && message.contains("nothing was deleted"), "{message}");
    }

    // The audit log names who did it and holds the contract as it was.
    let audit: AuditListResponse = client
        .get(format!("{base}/v1/audit?limit=50"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(audit.chain_valid);
    let entries: Vec<_> = audit.events.iter().filter(|e| e.action == "contract.deleted").collect();
    assert_eq!(entries.len(), 1, "one entry for the one delete that happened");
    let entry = entries[0];
    assert_eq!(entry.resource_type, "mission_contract");
    assert_eq!(entry.resource_id, "local/account-finder");
    assert_eq!(entry.department_id.as_deref(), Some("local"));
    assert!(!entry.actor.is_empty());
    let recorded: MissionContract = serde_json::from_value(entry.details["contract"].clone()).unwrap();
    assert_eq!(recorded, saved);

    // The run judged under the contract is kept, verdict and all.
    let kept: RunDetailResponse = client
        .get(format!("{base}/v1/runs/{}", before.run.id))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(kept
        .analyzed
        .report
        .engineering
        .failure_codes
        .contains(&FailureCode::ContractInvariantViolation));

    // The next run of that agent is judged without the contract.
    let after = ingest(&client, base, &make_clean_run("local", "account-finder")).await;
    assert!(!after
        .report
        .engineering
        .failure_codes
        .contains(&FailureCode::ContractInvariantViolation));
    let runs: ListRunsResponse = client
        .get(format!("{base}/v1/runs?agent_id=account-finder"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(runs.runs.iter().filter(|r| r.identity.agent_id == "account-finder").count(), 2);
}

#[tokio::test]
async fn test_contract_delete_on_a_hub_follows_the_same_keys_as_saving_one() {
    let client = Client::new();
    let store = Arc::new(SqliteStore::in_memory().await.expect("hub sqlite"));
    let admin_key = "fm_live_hub_root_admin";
    bootstrap_api_keys(store.as_ref(), true, Some(admin_key), None, None, None)
        .await
        .expect("bootstrap admin key");
    let hub = spawn_server(AppState::server(store.clone())).await;
    let base = &hub.base_url;

    for dept in ["sales", "support"] {
        let put = client
            .put(format!("{base}/v1/contracts/lead-finder"))
            .bearer_auth(admin_key)
            .json(&contract_with_floor(dept, "lead-finder", 3))
            .send()
            .await
            .unwrap();
        assert_eq!(put.status(), StatusCode::OK, "{dept}");
    }

    let sales_engineer =
        create_test_key(&client, base, admin_key, "sales-eng", Some("sales"), &["engineer"]).await;
    let sales_operator =
        create_test_key(&client, base, admin_key, "sales-ops", Some("sales"), &["operator"]).await;

    // No key, an operator key, and an engineer key for another department are refused.
    let no_key = client
        .delete(format!("{base}/v1/contracts/lead-finder?department_id=sales"))
        .send()
        .await
        .unwrap();
    assert_eq!(no_key.status(), StatusCode::UNAUTHORIZED);
    let operator = client
        .delete(format!("{base}/v1/contracts/lead-finder?department_id=sales"))
        .bearer_auth(&sales_operator)
        .send()
        .await
        .unwrap();
    assert_eq!(operator.status(), StatusCode::FORBIDDEN);
    let other_department = client
        .delete(format!("{base}/v1/contracts/lead-finder?department_id=support"))
        .bearer_auth(&sales_engineer)
        .send()
        .await
        .unwrap();
    assert_eq!(other_department.status(), StatusCode::FORBIDDEN);
    assert!(store.get_contract("sales", "lead-finder").await.unwrap().is_some());
    assert!(store.get_contract("support", "lead-finder").await.unwrap().is_some());

    // The engineer for the department may, and without naming it the key's own is used.
    let allowed = client
        .delete(format!("{base}/v1/contracts/lead-finder"))
        .bearer_auth(&sales_engineer)
        .send()
        .await
        .unwrap();
    assert_eq!(allowed.status(), StatusCode::OK);
    assert!(store.get_contract("sales", "lead-finder").await.unwrap().is_none());
    assert!(store.get_contract("support", "lead-finder").await.unwrap().is_some());

    let audit: AuditListResponse = client
        .get(format!("{base}/v1/audit?limit=50"))
        .bearer_auth(admin_key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let entry = audit
        .events
        .iter()
        .find(|e| e.action == "contract.deleted")
        .expect("the delete is in the audit log");
    assert_eq!(entry.actor, "key:sales-eng");
    assert_eq!(entry.resource_id, "sales/lead-finder");
    assert_eq!(entry.details["contract"]["invariants"]["min_output_count"], json!(3));
}

#[tokio::test]
async fn test_healthz_names_the_second_review_model_and_never_its_key_or_address() {
    use fm_server::cli::{build_critic_worker, CriticArgs};
    let client = Client::new();

    // The default, the offline rule checker, has no model to name.
    let store = Arc::new(SqliteStore::in_memory().await.expect("sqlite"));
    let default_server = spawn_server(AppState::local(store)).await;
    let raw: serde_json::Value = client
        .get(format!("{}/healthz", default_server.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(raw["critic_provider"], "deterministic_replay");
    assert!(raw.get("critic_model").is_none(), "{raw}");

    // A separate model: its name is told, its key and address are not.
    let critic = build_critic_worker(&CriticArgs {
        critic: "openai".to_string(),
        critic_model: Some("tiny-review-model".to_string()),
        critic_url: Some("http://127.0.0.1:9/v1".to_string()),
        critic_api_key: Some("fm-test-critic-key-123".to_string()),
        critic_vpc_local: false,
    })
    .expect("critic");
    let store = Arc::new(SqliteStore::in_memory().await.expect("sqlite"));
    let mut state = AppState::local(store);
    state.critic = Arc::new(critic);
    let with_model = spawn_server(state).await;
    let body = client
        .get(format!("{}/healthz", with_model.base_url))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let raw: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(raw["critic_provider"], "openai_compatible");
    assert_eq!(raw["critic_model"], "tiny-review-model");
    assert!(!body.contains("fm-test-critic-key-123"), "{body}");
    assert!(!body.contains("127.0.0.1:9"), "{body}");
}

#[tokio::test]
async fn test_notification_click_setting_is_saved_on_its_own() {
    use fm_core::PublicIntegrationSettings;
    let store = Arc::new(SqliteStore::in_memory().await.expect("sqlite"));
    let srv = spawn_server(AppState::local(store)).await;
    let client = Client::new();
    let put = |body: serde_json::Value| {
        let client = client.clone();
        let url = format!("{}/v1/settings", srv.base_url);
        async move {
            let resp = client.put(url).json(&body).send().await.unwrap();
            assert_eq!(resp.status(), StatusCode::OK);
            resp.json::<PublicIntegrationSettings>().await.unwrap()
        }
    };

    // Saving only other fields leaves it off.
    let saved = put(json!({ "linear_team_id": "team-eng-1" })).await;
    assert!(!saved.notification_click_opens_run);
    assert!(!saved.desktop_notifications_enabled);

    // Switching it on changes nothing else about notifications.
    let saved = put(json!({ "notification_click_opens_run": true })).await;
    assert!(saved.notification_click_opens_run);
    assert!(!saved.desktop_notifications_enabled, "notifications stay as they were");

    let saved = put(json!({ "desktop_notifications_enabled": true })).await;
    assert!(saved.desktop_notifications_enabled);
    assert!(saved.notification_click_opens_run, "saving another field keeps it on");

    let saved = put(json!({ "notification_click_opens_run": false })).await;
    assert!(!saved.notification_click_opens_run);
    assert!(saved.desktop_notifications_enabled, "switching it off leaves notifications on");

    let read: PublicIntegrationSettings = client
        .get(format!("{}/v1/settings", srv.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(!read.notification_click_opens_run);
    assert!(read.desktop_notifications_enabled);
}

#[tokio::test]
async fn test_healthz_names_the_hub_dashboard_without_its_secrets() {
    let client = Client::new();
    let health = |base: String, key: Option<&'static str>| {
        let client = client.clone();
        async move {
            let mut request = client.get(format!("{base}/healthz"));
            if let Some(key) = key {
                request = request.bearer_auth(key);
            }
            let body = request.send().await.unwrap().text().await.unwrap();
            (serde_json::from_str::<serde_json::Value>(&body).unwrap(), body)
        }
    };

    // No hub: no hub_address key at all.
    let store = Arc::new(SqliteStore::in_memory().await.expect("sqlite"));
    let plain = spawn_server(AppState::local(store)).await;
    let (raw, _) = health(plain.base_url.clone(), None).await;
    assert!(raw.get("hub_address").is_none(), "{raw}");

    // A hub given with a user, a password, a path and a query: only scheme, host and port.
    // Nothing listens at the hub address; the sync loop is not started here.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let store = Arc::new(SqliteStore::in_memory().await.expect("sqlite"));
    let mut state = AppState::local(store);
    state.sync_config = Some(SyncConfig::new(
        format!("http://user:pw@127.0.0.1:{port}/x?y=1"),
        None,
        60,
    ));
    let synced = spawn_server(state).await;
    let (raw, body) = health(synced.base_url.clone(), None).await;
    assert_eq!(raw["hub_address"], format!("http://127.0.0.1:{port}"), "{raw}");
    for secret in ["user:", ":pw@", "/x", "y=1"] {
        assert!(!body.contains(secret), "{secret} in {body}");
    }
    let parsed: HealthResponse = serde_json::from_str(&body).unwrap();
    assert_eq!(parsed.hub_address, Some(format!("http://127.0.0.1:{port}")));

    // A companion that requires a key tells a caller without one nothing about its hub.
    let store = Arc::new(SqliteStore::in_memory().await.expect("sqlite"));
    let admin_key = "fm_live_test_open_admin_key";
    bootstrap_api_keys(store.as_ref(), true, Some(admin_key), None, None, None)
        .await
        .expect("bootstrap keys");
    let mut state = AppState::local(store);
    state.require_auth = true;
    state.sync_config = Some(SyncConfig::new(format!("http://127.0.0.1:{port}"), None, 60));
    let locked = spawn_server(state).await;
    let (raw, _) = health(locked.base_url.clone(), None).await;
    assert_eq!(raw["auth_required"], true, "{raw}");
    assert!(raw.get("hub_address").is_none(), "{raw}");
    let (raw, _) = health(locked.base_url.clone(), Some(admin_key)).await;
    assert_eq!(raw["hub_address"], format!("http://127.0.0.1:{port}"), "{raw}");
}
