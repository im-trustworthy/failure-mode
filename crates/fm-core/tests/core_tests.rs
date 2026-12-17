use chrono::{Duration, TimeZone, Utc};
use fm_core::{
    normalize_otlp_traces, AgentFleetSummary, AnalyzedRun, ApiKeyRecord, AuditEvent,
    BaselineSample, BaselineSnapshot, ContractInvariants, CriticPolicy, CriticVerdict,
    DataClassification, DeploymentMode, EngineeringReport, FailureCode, FailureCodeCount,
    FeedbackKind, Finding, FleetSummary, MissionContract, OperatorReport, OtlpAnyValue,
    OtlpError, OtlpExportTraceRequest, OutboxItem, RedactedRun, RedactionSummary, RiskTier,
    RoleScope, RunCoverage, RunFeedback, RunFilter, RunIdentity, RunReport, RunStatus,
    RunSummary, Severity,
    Span, SpanError, SpanKind, SpanStatus, SyncBatch, SyncBundle, Tier1Result, UnredactedRun,
    VerdictStatus,
};
use serde_json::{json, Map, Value};
use uuid::Uuid;

fn sample_identity() -> RunIdentity {
    RunIdentity {
        department_id: "sales-ops".to_string(),
        user_id: "alice".to_string(),
        host_id: "macbook-pro-01".to_string(),
        agent_id: "lead-finder".to_string(),
        deployment_mode: DeploymentMode::Local,
        agent_version: Some("1.4.2".to_string()),
        model: Some("gpt-4o-mini".to_string()),
    }
}

fn make_span(id: &str, kind: SpanKind, status: SpanStatus) -> Span {
    let t0 = Utc.with_ymd_and_hms(2026, 12, 9, 12, 0, 0).unwrap();
    Span {
        id: id.to_string(),
        parent_id: None,
        name: format!("span-{id}"),
        kind,
        started_at: t0,
        ended_at: t0 + Duration::milliseconds(250),
        status,
        input: None,
        output: None,
        attributes: Map::new(),
        error: None,
    }
}

// ============================================================================
// 1. OTLP/HTTP GenAI Trace Normalization Tests
// ============================================================================

#[test]
fn otlp_camelcase_standard_all_value_types_and_identity() {
    let payload_json = json!({
        "resourceSpans": [
            {
                "resource": {
                    "attributes": [
                        { "key": "service.name", "value": { "stringValue": "prospect-agent" } },
                        { "key": "service.namespace", "value": { "stringValue": "growth" } },
                        { "key": "service.version", "value": { "stringValue": "2.3.0" } },
                        { "key": "enduser.id", "value": { "stringValue": "bob@acme.io" } },
                        { "key": "host.name", "value": { "stringValue": "worker-east-1" } },
                        { "key": "failuremode.deployment_mode", "value": { "stringValue": "cloud" } },
                        { "key": "failuremode.mission", "value": { "stringValue": "Find 50 enterprise leads" } }
                    ]
                },
                "scopeSpans": [
                    {
                        "scope": { "name": "opentelemetry.instrumentation.genai", "version": "0.5.0" },
                        "spans": [
                            {
                                "traceId": "0102030405060708090a0b0c0d0e0f10",
                                "spanId": "1111111111111111",
                                "parentSpanId": "",
                                "name": "invoke_agent",
                                "kind": 1,
                                "startTimeUnixNano": "1700000000000000000",
                                "endTimeUnixNano": 1700000002500000000_i64,
                                "status": { "code": "STATUS_CODE_OK" },
                                "attributes": [
                                    { "key": "gen_ai.operation.name", "value": { "stringValue": "invoke_agent" } },
                                    { "key": "gen_ai.response.model", "value": { "stringValue": "claude-sonnet-4" } },
                                    { "key": "gen_ai.usage.input_tokens", "value": { "intValue": "1200" } },
                                    { "key": "gen_ai.usage.output_tokens", "value": { "intValue": 350 } },
                                    { "key": "custom.enabled", "value": { "boolValue": true } },
                                    { "key": "custom.score", "value": { "doubleValue": 0.925 } },
                                    {
                                        "key": "custom.tags",
                                        "value": {
                                            "arrayValue": {
                                                "values": [
                                                    { "stringValue": "enterprise" },
                                                    { "intValue": "42" },
                                                    { "boolValue": false }
                                                ]
                                            }
                                        }
                                    },
                                    {
                                        "key": "custom.metadata",
                                        "value": {
                                            "kvlistValue": {
                                                "values": [
                                                    { "key": "region", "value": { "stringValue": "us-east" } },
                                                    { "key": "retries", "value": { "intValue": 3 } }
                                                ]
                                            }
                                        }
                                    },
                                    {
                                        "key": "failuremode.final_output",
                                        "value": {
                                            "stringValue": "{\"leads\":[{\"name\":\"Acme\"},{\"name\":\"Globex\"}]}"
                                        }
                                    }
                                ]
                            }
                        ]
                    }
                ]
            }
        ]
    });

    let req: OtlpExportTraceRequest = serde_json::from_value(payload_json).unwrap();
    let runs = normalize_otlp_traces(req, Some("fallback-dept")).unwrap();
    assert_eq!(runs.len(), 1);

    let run = &runs[0];
    assert_eq!(
        run.id,
        Uuid::parse_str("0102030405060708090a0b0c0d0e0f10").unwrap()
    );
    assert_eq!(run.identity.department_id, "growth");
    assert_eq!(run.identity.user_id, "bob@acme.io");
    assert_eq!(run.identity.host_id, "worker-east-1");
    assert_eq!(run.identity.agent_id, "prospect-agent");
    assert_eq!(run.identity.deployment_mode, DeploymentMode::Cloud);
    assert_eq!(run.identity.agent_version.as_deref(), Some("2.3.0"));
    assert_eq!(run.identity.model.as_deref(), Some("claude-sonnet-4"));
    assert_eq!(
        run.mission_override.as_deref(),
        Some("Find 50 enterprise leads")
    );
    assert_eq!(run.status, RunStatus::Ok);
    assert_eq!(run.token_count, Some(1550));
    assert_eq!(run.output_item_count, Some(2));
    assert_eq!(
        run.final_output,
        json!({ "leads": [{ "name": "Acme" }, { "name": "Globex" }] })
    );
    assert_eq!(
        run.attributes.get("otlp.trace_id"),
        Some(&json!("0102030405060708090a0b0c0d0e0f10"))
    );

    // Check timestamps (2500ms duration)
    assert_eq!(run.started_at.timestamp(), 1_700_000_000);
    assert_eq!(run.ended_at.timestamp_millis(), 1_700_000_002_500);

    // Check parsed OTLP AnyValue variants on span attributes
    assert_eq!(run.spans.len(), 1);
    let span = &run.spans[0];
    assert_eq!(span.id, "1111111111111111");
    assert_eq!(span.parent_id, None);
    assert_eq!(span.kind, SpanKind::Llm);
    assert_eq!(span.status, SpanStatus::Ok);
    assert_eq!(span.attributes.get("gen_ai.usage.input_tokens"), Some(&json!(1200)));
    assert_eq!(span.attributes.get("gen_ai.usage.output_tokens"), Some(&json!(350)));
    assert_eq!(span.attributes.get("custom.enabled"), Some(&json!(true)));
    assert_eq!(span.attributes.get("custom.score"), Some(&json!(0.925)));
    assert_eq!(
        span.attributes.get("custom.tags"),
        Some(&json!(["enterprise", 42, false]))
    );
    assert_eq!(
        span.attributes.get("custom.metadata"),
        Some(&json!({ "region": "us-east", "retries": 3 }))
    );
}

#[test]
fn otlp_snake_case_aliases_supported() {
    let payload_json = json!({
        "resource_spans": [
            {
                "resource": {
                    "attributes": [
                        { "key": "failuremode.agent_id", "value": { "string_value": "snake-agent" } },
                        { "key": "failuremode.deployment_mode", "value": { "string_value": "hub_synced" } }
                    ]
                },
                "scope_spans": [
                    {
                        "spans": [
                            {
                                "trace_id": "aabbccddeeff00112233445566778899",
                                "span_id": "span-root",
                                "parent_span_id": "",
                                "name": "agent.run",
                                "start_time_unix_nano": "1700000100000000000",
                                "end_time_unix_nano": "1700000101000000000",
                                "status": { "code": 1 },
                                "attributes": [
                                    { "key": "gen_ai.usage.prompt_tokens", "value": { "int_value": "400" } },
                                    { "key": "gen_ai.usage.completion_tokens", "value": { "int_value": 100 } },
                                    { "key": "flag.active", "value": { "bool_value": true } },
                                    { "key": "metric.ratio", "value": { "double_value": 0.5 } },
                                    {
                                        "key": "nested.arr",
                                        "value": { "array_value": { "values": [{ "int_value": "7" }] } }
                                    },
                                    {
                                        "key": "nested.obj",
                                        "value": {
                                            "kvlist_value": {
                                                "values": [{ "key": "k", "value": { "string_value": "v" } }]
                                            }
                                        }
                                    },
                                    {
                                        "key": "failuremode.final_output",
                                        "value": { "string_value": "{\"items\": [1, 2, 3]}" }
                                    }
                                ],
                                "events": [
                                    {
                                        "name": "checkpoint",
                                        "time_unix_nano": "1700000100500000000",
                                        "attributes": []
                                    }
                                ]
                            }
                        ]
                    }
                ]
            }
        ]
    });

    let req: OtlpExportTraceRequest = serde_json::from_value(payload_json).unwrap();
    let runs = normalize_otlp_traces(req, Some("dept-default")).unwrap();
    assert_eq!(runs.len(), 1);
    let run = &runs[0];
    assert_eq!(
        run.id,
        Uuid::parse_str("aabbccddeeff00112233445566778899").unwrap()
    );
    assert_eq!(run.identity.department_id, "dept-default");
    assert_eq!(run.identity.agent_id, "snake-agent");
    assert_eq!(run.identity.deployment_mode, DeploymentMode::HubSynced);
    assert_eq!(run.token_count, Some(500));
    assert_eq!(run.output_item_count, Some(3));
    assert_eq!(run.status, RunStatus::Ok);
    assert_eq!(run.spans[0].attributes.get("flag.active"), Some(&json!(true)));
    assert_eq!(run.spans[0].attributes.get("metric.ratio"), Some(&json!(0.5)));
    assert_eq!(run.spans[0].attributes.get("nested.arr"), Some(&json!([7])));
    assert_eq!(
        run.spans[0].attributes.get("nested.obj"),
        Some(&json!({ "k": "v" }))
    );
}

#[test]
fn otlp_multi_trace_grouping_and_deterministic_uuid_mapping() {
    let hex_trace = "1234567890abcdef1234567890abcdef";
    let non_hex_trace = "custom-trace-non-hex-xyz";

    let payload_json = json!({
        "resourceSpans": [
            {
                "resource": {
                    "attributes": [
                        { "key": "service.name", "value": { "stringValue": "multi-agent" } }
                    ]
                },
                "scopeSpans": [
                    {
                        "spans": [
                            {
                                "traceId": hex_trace,
                                "spanId": "hex-child",
                                "parentSpanId": "hex-root",
                                "name": "tool.lookup",
                                "startTimeUnixNano": "1700000010500000000",
                                "endTimeUnixNano": "1700000011000000000",
                                "status": { "code": 1 }
                            },
                            {
                                "traceId": non_hex_trace,
                                "spanId": "custom-root",
                                "name": "agent.entry",
                                "startTimeUnixNano": "1700000020000000000",
                                "endTimeUnixNano": "1700000022000000000",
                                "status": { "code": 1 }
                            },
                            {
                                "traceId": hex_trace,
                                "spanId": "hex-root",
                                "name": "agent.entry",
                                "startTimeUnixNano": "1700000010000000000",
                                "endTimeUnixNano": "1700000012000000000",
                                "status": { "code": 1 }
                            },
                            {
                                "traceId": non_hex_trace,
                                "spanId": "custom-child",
                                "parentSpanId": "custom-root",
                                "name": "tool.write",
                                "startTimeUnixNano": "1700000020500000000",
                                "endTimeUnixNano": "1700000021500000000",
                                "status": { "code": 1 }
                            }
                        ]
                    }
                ]
            }
        ]
    });

    let req1: OtlpExportTraceRequest = serde_json::from_value(payload_json.clone()).unwrap();
    let req2: OtlpExportTraceRequest = serde_json::from_value(payload_json).unwrap();
    let runs1 = normalize_otlp_traces(req1, None).unwrap();
    let runs2 = normalize_otlp_traces(req2, None).unwrap();

    assert_eq!(runs1.len(), 2);
    assert_eq!(runs2.len(), 2);

    // BTreeMap ordering puts "1234..." before "custom-..."
    let hex_run = &runs1[0];
    let custom_run = &runs1[1];

    // Valid 32-hex traceId parses directly to UUID
    assert_eq!(hex_run.id, Uuid::parse_str(hex_trace).unwrap());
    // Non-hex traceId deterministically maps via UUID v5 (NAMESPACE_OID)
    assert_eq!(
        custom_run.id,
        Uuid::new_v5(&Uuid::NAMESPACE_OID, non_hex_trace.as_bytes())
    );
    // Repeated normalization yields identical IDs
    assert_eq!(hex_run.id, runs2[0].id);
    assert_eq!(custom_run.id, runs2[1].id);

    // Spans within each trace are grouped and sorted by started_at
    assert_eq!(hex_run.spans.len(), 2);
    assert_eq!(hex_run.spans[0].id, "hex-root");
    assert_eq!(hex_run.spans[1].id, "hex-child");
    assert_eq!(hex_run.started_at.timestamp(), 1_700_000_010);
    assert_eq!(hex_run.ended_at.timestamp(), 1_700_000_012);

    assert_eq!(custom_run.spans.len(), 2);
    assert_eq!(custom_run.spans[0].id, "custom-root");
    assert_eq!(custom_run.spans[1].id, "custom-child");
    assert_eq!(custom_run.started_at.timestamp(), 1_700_000_020);
    assert_eq!(custom_run.ended_at.timestamp(), 1_700_000_022);
}

#[test]
fn otlp_root_ok_with_child_tool_http_429_preserves_silent_failure_shape() {
    let payload_json = json!({
        "resourceSpans": [
            {
                "resource": {
                    "attributes": [
                        { "key": "service.name", "value": { "stringValue": "crm-enricher" } }
                    ]
                },
                "scopeSpans": [
                    {
                        "spans": [
                            {
                                "traceId": "deadbeefdeadbeefdeadbeefdeadbeef",
                                "spanId": "root-1",
                                "name": "enrich_leads",
                                "startTimeUnixNano": "1700000000000000000",
                                "endTimeUnixNano": "1700000003000000000",
                                "status": { "code": 1 },
                                "attributes": [
                                    { "key": "gen_ai.operation.name", "value": { "stringValue": "invoke_agent" } },
                                    { "key": "failuremode.final_output", "value": { "stringValue": "{\"leads\": [{\"id\": 1}]}" } }
                                ]
                            },
                            {
                                "traceId": "deadbeefdeadbeefdeadbeefdeadbeef",
                                "spanId": "tool-429",
                                "parentSpanId": "root-1",
                                "name": "tool.crm_search",
                                "startTimeUnixNano": "1700000001000000000",
                                "endTimeUnixNano": "1700000002000000000",
                                "attributes": [
                                    { "key": "gen_ai.tool.name", "value": { "stringValue": "crm_search" } },
                                    { "key": "http.response.status_code", "value": { "intValue": "429" } },
                                    { "key": "error.type", "value": { "stringValue": "rate_limit_exceeded" } }
                                ]
                            }
                        ]
                    }
                ]
            }
        ]
    });

    let req: OtlpExportTraceRequest = serde_json::from_value(payload_json).unwrap();
    let runs = normalize_otlp_traces(req, None).unwrap();
    assert_eq!(runs.len(), 1);

    let run = &runs[0];
    // Crucial for silent-failure detection: root span succeeded so run status stays Ok!
    assert_eq!(run.status, RunStatus::Ok);
    assert_eq!(run.output_item_count, Some(1));

    let tool_span = run.spans.iter().find(|s| s.id == "tool-429").unwrap();
    assert_eq!(tool_span.kind, SpanKind::Tool);
    assert_eq!(tool_span.parent_id.as_deref(), Some("root-1"));
    assert_eq!(tool_span.status, SpanStatus::Error);

    let err = tool_span
        .error
        .as_ref()
        .expect("child 429 span must carry SpanError");
    assert_eq!(err.http_status, Some(429));
    assert_eq!(err.code.as_deref(), Some("rate_limit_exceeded"));
    assert_eq!(err.message, "HTTP status 429");
}

#[test]
fn otlp_root_with_all_zero_parent_span_id_propagates_error_status() {
    let payload_json = json!({
        "resourceSpans": [{
            "scopeSpans": [{
                "spans": [{
                    "traceId": "00112233445566778899aabbccddeeff",
                    "spanId": "root-zero-parent",
                    "parentSpanId": "0000000000000000",
                    "name": "agent.run",
                    "status": { "code": 2, "message": "fatal crash" }
                }]
            }]
        }]
    });

    let req: OtlpExportTraceRequest = serde_json::from_value(payload_json).unwrap();
    let runs = normalize_otlp_traces(req, None).unwrap();
    assert_eq!(runs[0].spans[0].parent_id, None);
    assert_eq!(runs[0].status, RunStatus::Error);
}

#[test]
fn otlp_span_kind_inference_io_json_parsing_tokens_and_exception_events() {
    let payload_json = json!({
        "resourceSpans": [{
            "resource": {
                "attributes": [
                    { "key": "service.name", "value": { "stringValue": "research-agent" } }
                ]
            },
            "scopeSpans": [{
                "spans": [
                    {
                        "traceId": "feedfacefeedfacefeedfacefeedface",
                        "spanId": "s-internal",
                        "name": "workflow.orchestrate",
                        "startTimeUnixNano": "1700000000000000000",
                        "endTimeUnixNano": "1700000005000000000",
                        "status": { "code": "OK" },
                        "attributes": [
                            { "key": "failuremode.final_output", "value": { "stringValue": "{\"leads\":[{\"id\":1},{\"id\":2},{\"id\":3}]}" } }
                        ]
                    },
                    {
                        "traceId": "feedfacefeedfacefeedfacefeedface",
                        "spanId": "s-llm",
                        "parentSpanId": "s-internal",
                        "name": "openai.chat",
                        "startTimeUnixNano": "1700000001000000000",
                        "endTimeUnixNano": "1700000002000000000",
                        "status": { "code": 1 },
                        "attributes": [
                            { "key": "gen_ai.operation.name", "value": { "stringValue": "chat" } },
                            { "key": "gen_ai.request.model", "value": { "stringValue": "gpt-4o" } },
                            { "key": "gen_ai.usage.input_tokens", "value": { "intValue": 300 } },
                            { "key": "gen_ai.usage.output_tokens", "value": { "intValue": "120" } },
                            { "key": "gen_ai.completion", "value": { "stringValue": "intermediate reasoning step" } }
                        ]
                    },
                    {
                        "traceId": "feedfacefeedfacefeedfacefeedface",
                        "spanId": "s-tool",
                        "parentSpanId": "s-internal",
                        "name": "mcp.apollo.search",
                        "startTimeUnixNano": "1700000002000000000",
                        "endTimeUnixNano": "1700000003000000000",
                        "status": { "code": 1 },
                        "attributes": [
                            { "key": "gen_ai.operation.name", "value": { "stringValue": "execute_tool" } },
                            { "key": "gen_ai.tool.call.arguments", "value": { "stringValue": "{\"query\":\"VP Sales\",\"page\":1}" } },
                            { "key": "gen_ai.tool.call.result", "value": { "stringValue": "[{\"id\":1},{\"id\":2}]" } },
                            { "key": "failuremode.token_count", "value": { "intValue": 80 } }
                        ]
                    },
                    {
                        "traceId": "feedfacefeedfacefeedfacefeedface",
                        "spanId": "s-http",
                        "parentSpanId": "s-internal",
                        "name": "GET /v2/accounts",
                        "startTimeUnixNano": "1700000003000000000",
                        "endTimeUnixNano": "1700000004000000000",
                        "attributes": [
                            { "key": "http.request.method", "value": { "stringValue": "GET" } },
                            { "key": "http.response.status_code", "value": { "intValue": 200 } },
                            { "key": "error.type", "value": { "stringValue": "GraphQLPartialError" } }
                        ]
                    },
                    {
                        "traceId": "feedfacefeedfacefeedfacefeedface",
                        "spanId": "s-exc",
                        "parentSpanId": "s-internal",
                        "name": "tool:fallback_scraper",
                        "startTimeUnixNano": "1700000004000000000",
                        "endTimeUnixNano": "1700000004500000000",
                        "attributes": [
                            { "key": "gen_ai.tool.call.arguments", "value": { "stringValue": "{not valid json" } }
                        ],
                        "events": [
                            {
                                "name": "exception",
                                "timeUnixNano": "1700000004200000000",
                                "attributes": [
                                    { "key": "exception.type", "value": { "stringValue": "TimeoutError" } },
                                    { "key": "exception.message", "value": { "stringValue": "upstream timed out after 5s" } }
                                ]
                            }
                        ]
                    }
                ]
            }]
        }]
    });

    let req: OtlpExportTraceRequest = serde_json::from_value(payload_json).unwrap();
    let runs = normalize_otlp_traces(req, None).unwrap();
    assert_eq!(runs.len(), 1);
    let run = &runs[0];

    // Explicit failuremode.final_output on root span is NOT overwritten by child gen_ai.completion
    assert_eq!(
        run.final_output,
        json!({ "leads": [{ "id": 1 }, { "id": 2 }, { "id": 3 }] })
    );
    assert_eq!(run.output_item_count, Some(3));
    // Token summation across spans: 300 + 120 + 80 = 500
    assert_eq!(run.token_count, Some(500));
    assert_eq!(run.status, RunStatus::Ok);

    // Span kind inference
    let s_internal = run.spans.iter().find(|s| s.id == "s-internal").unwrap();
    let s_llm = run.spans.iter().find(|s| s.id == "s-llm").unwrap();
    let s_tool = run.spans.iter().find(|s| s.id == "s-tool").unwrap();
    let s_http = run.spans.iter().find(|s| s.id == "s-http").unwrap();
    let s_exc = run.spans.iter().find(|s| s.id == "s-exc").unwrap();

    assert_eq!(s_internal.kind, SpanKind::Internal);
    assert_eq!(s_llm.kind, SpanKind::Llm);
    assert_eq!(s_tool.kind, SpanKind::Tool);
    assert_eq!(s_http.kind, SpanKind::Http);
    assert_eq!(s_exc.kind, SpanKind::Tool);

    // Embedded JSON parsing for tool call arguments & result
    assert_eq!(
        s_tool.input,
        Some(json!({ "query": "VP Sales", "page": 1 }))
    );
    assert_eq!(s_tool.output, Some(json!([{ "id": 1 }, { "id": 2 }])));
    // Invalid JSON string falls back cleanly to raw string
    assert_eq!(s_exc.input, Some(json!("{not valid json")));

    // Non-error HTTP 200 with error.type uses error.type as message instead of "HTTP status 200"
    let http_err = s_http.error.as_ref().unwrap();
    assert_eq!(http_err.http_status, Some(200));
    assert_eq!(http_err.code.as_deref(), Some("GraphQLPartialError"));
    assert_eq!(http_err.message, "GraphQLPartialError");

    // Exception event marks span as Error and extracts type & message
    assert_eq!(s_exc.status, SpanStatus::Error);
    let exc_err = s_exc.error.as_ref().unwrap();
    assert_eq!(exc_err.code.as_deref(), Some("TimeoutError"));
    assert_eq!(exc_err.message, "upstream timed out after 5s");
    assert_eq!(exc_err.http_status, None);
}

#[test]
fn otlp_output_item_count_inference_variants() {
    let cases: Vec<(&str, Value, Option<u64>)> = vec![
        ("top-level array", json!([1, 2, 3, 4]), Some(4)),
        ("items array", json!({ "items": ["a", "b"] }), Some(2)),
        ("results array", json!({ "results": [1, 2, 3] }), Some(3)),
        ("leads array", json!({ "leads": [{ "id": 1 }] }), Some(1)),
        ("records array", json!({ "records": [] }), Some(0)),
        ("rows array", json!({ "rows": [1, 2, 3, 4, 5] }), Some(5)),
        ("data array", json!({ "data": ["x"] }), Some(1)),
        ("count scalar", json!({ "count": 17 }), Some(17)),
        ("total scalar", json!({ "total": "23" }), Some(23)),
        ("returned_count scalar", json!({ "returned_count": 9 }), Some(9)),
        ("plain text", json!("all done"), None),
    ];

    for (label, output_val, expected_count) in cases {
        let encoded = match &output_val {
            Value::String(s) => s.clone(),
            other => serde_json::to_string(other).unwrap(),
        };
        let payload_json = json!({
            "resourceSpans": [{
                "scopeSpans": [{
                    "spans": [{
                        "traceId": format!("trace-{label}"),
                        "spanId": "s1",
                        "name": "root",
                        "attributes": [
                            { "key": "failuremode.final_output", "value": { "stringValue": encoded } }
                        ]
                    }]
                }]
            }]
        });
        let req: OtlpExportTraceRequest = serde_json::from_value(payload_json).unwrap();
        let runs = normalize_otlp_traces(req, None).unwrap();
        assert_eq!(
            runs[0].output_item_count, expected_count,
            "mismatch for output inference case: {label}"
        );
        assert_eq!(runs[0].token_count, None);
    }
}

#[test]
fn otlp_empty_payload_returns_empty_payload_error() {
    // Completely empty request
    let empty_req: OtlpExportTraceRequest = serde_json::from_value(json!({})).unwrap();
    assert!(matches!(
        normalize_otlp_traces(empty_req, None),
        Err(OtlpError::EmptyPayload)
    ));

    // Nested resourceSpans / scopeSpans with zero spans
    let nested_empty: OtlpExportTraceRequest = serde_json::from_value(json!({
        "resourceSpans": [
            { "scopeSpans": [ { "spans": [] } ] }
        ]
    }))
    .unwrap();
    assert!(matches!(
        normalize_otlp_traces(nested_empty, None),
        Err(OtlpError::EmptyPayload)
    ));
}

#[test]
fn otlp_any_value_into_json_edge_cases() {
    let empty = OtlpAnyValue::default();
    assert_eq!(empty.into_json(), Value::Null);

    let trimmed_int: OtlpAnyValue = serde_json::from_value(json!({ "intValue": " -42 " })).unwrap();
    assert_eq!(trimmed_int.into_json(), json!(-42));

    let non_numeric_int: OtlpAnyValue =
        serde_json::from_value(json!({ "intValue": "not-an-int" })).unwrap();
    assert_eq!(non_numeric_int.into_json(), json!("not-an-int"));
}

// ============================================================================
// 2. Domain Model & Security Boundary Tests
// ============================================================================

#[test]
fn unredacted_run_minimal_json_deserialization_uses_defaults() {
    let minimal = json!({
        "identity": {
            "department_id": "engineering",
            "user_id": "dev-1",
            "host_id": "workstation-7",
            "agent_id": "code-reviewer"
        }
    });

    let before = Utc::now() - Duration::seconds(2);
    let run: UnredactedRun = serde_json::from_value(minimal).unwrap();
    let after = Utc::now() + Duration::seconds(2);

    assert_ne!(run.id, Uuid::nil());
    assert!(run.started_at >= before && run.started_at <= after);
    assert!(run.ended_at >= before && run.ended_at <= after);
    assert_eq!(run.status, RunStatus::Ok);
    assert!(run.spans.is_empty());
    assert_eq!(run.final_output, Value::Null);
    assert_eq!(run.output_item_count, None);
    assert_eq!(run.token_count, None);
    assert_eq!(run.mission_override, None);
    assert!(run.attributes.is_empty());

    assert_eq!(run.identity.department_id, "engineering");
    assert_eq!(run.identity.deployment_mode, DeploymentMode::Local);
    assert_eq!(run.identity.agent_version, None);
    assert_eq!(run.identity.model, None);
}

#[test]
fn redacted_run_from_scrubbed_from_rescrubbed_duration_and_tool_count() {
    let t0 = Utc.with_ymd_and_hms(2026, 12, 9, 10, 0, 0).unwrap();
    let mut unredacted = UnredactedRun::new(sample_identity());
    unredacted.started_at = t0;
    unredacted.ended_at = t0 + Duration::milliseconds(1850);
    unredacted.output_item_count = Some(12);
    unredacted.token_count = Some(980);
    unredacted.mission_override = Some("secret mission sk-123".to_string());
    let expected_id = unredacted.id;

    let spans = vec![
        make_span("llm-1", SpanKind::Llm, SpanStatus::Ok),
        make_span("tool-1", SpanKind::Tool, SpanStatus::Ok),
        make_span("http-1", SpanKind::Http, SpanStatus::Error),
        make_span("internal-1", SpanKind::Internal, SpanStatus::Ok),
        make_span("other-1", SpanKind::Other, SpanStatus::Ok),
    ];

    let mut attrs = Map::new();
    attrs.insert("env".to_string(), json!("prod"));

    let summary1 = RedactionSummary {
        secrets_scrubbed: 2,
        categories: vec!["openai_key".to_string(), "email".to_string()],
        stages: vec!["local_regex".to_string()],
        ..Default::default()
    };

    let scrubbed = RedactedRun::from_scrubbed(
        unredacted,
        spans.clone(),
        json!({ "status": "scrubbed" }),
        attrs.clone(),
        Some("secret mission [REDACTED]".to_string()),
        summary1,
    );

    assert_eq!(scrubbed.id, expected_id);
    assert_eq!(scrubbed.duration_ms(), 1850);
    // Tool + Http only (2 spans); ignores Llm, Internal, Other
    assert_eq!(scrubbed.tool_call_count(), 2);
    assert_eq!(scrubbed.output_item_count, Some(12));
    assert_eq!(scrubbed.token_count, Some(980));
    assert_eq!(scrubbed.redaction_summary.secrets_scrubbed, 2);

    // Hub defense-in-depth rescrub merges summaries without duplicate categories/stages
    let summary2 = RedactionSummary {
        secrets_scrubbed: 1,
        categories: vec!["email".to_string(), "jwt".to_string()],
        stages: vec!["local_regex".to_string(), "hub_rescrub".to_string()],
        ..Default::default()
    };
    let mut rescrubbed = RedactedRun::from_rescrubbed(
        scrubbed,
        spans,
        json!({ "status": "double_scrubbed" }),
        attrs,
        Some("mission [REDACTED]".to_string()),
        summary2,
    );

    assert_eq!(rescrubbed.id, expected_id);
    assert_eq!(rescrubbed.final_output, json!({ "status": "double_scrubbed" }));
    assert_eq!(rescrubbed.redaction_summary.secrets_scrubbed, 3);
    assert_eq!(
        rescrubbed.redaction_summary.categories,
        vec!["openai_key", "email", "jwt"]
    );
    assert_eq!(
        rescrubbed.redaction_summary.stages,
        vec!["local_regex", "hub_rescrub"]
    );

    // Non-negative duration clamp when ended_at < started_at (clock skew)
    rescrubbed.ended_at = rescrubbed.started_at - Duration::seconds(5);
    assert_eq!(rescrubbed.duration_ms(), 0);
}

#[test]
fn redaction_summary_merge_saturates_and_deduplicates() {
    let mut base = RedactionSummary {
        secrets_scrubbed: u32::MAX - 1,
        categories: vec!["aws_key".to_string()],
        stages: vec!["stage_a".to_string()],
        ..Default::default()
    };
    let incoming = RedactionSummary {
        secrets_scrubbed: 10,
        categories: vec!["aws_key".to_string(), "ssn".to_string()],
        stages: vec!["stage_a".to_string(), "stage_b".to_string()],
        ..Default::default()
    };

    base.merge(incoming);
    assert_eq!(base.secrets_scrubbed, u32::MAX);
    assert_eq!(base.categories, vec!["aws_key", "ssn"]);
    assert_eq!(base.stages, vec!["stage_a", "stage_b"]);
}

#[test]
fn mission_contract_should_run_critic_all_policies() {
    let contract_with_policy = |policy: CriticPolicy| MissionContract {
        agent_id: "lead-finder".to_string(),
        mission: "Find verified B2B leads".to_string(),
        department: "sales".to_string(),
        risk_tier: RiskTier::High,
        data_classification: DataClassification::Restricted,
        invariants: ContractInvariants::default(),
        critic_policy: policy,
        ..Default::default()
    };

    // Never
    let never = contract_with_policy(CriticPolicy::Never);
    assert!(!never.should_run_critic(false, 0.0));
    assert!(!never.should_run_critic(true, 0.0));
    assert!(!never.should_run_critic(true, 0.99));

    // Always
    let always = contract_with_policy(CriticPolicy::Always);
    assert!(always.should_run_critic(false, 0.99));
    assert!(always.should_run_critic(false, 1.0));
    assert!(always.should_run_critic(true, 0.5));

    // OnFlagOnly
    let on_flag = contract_with_policy(CriticPolicy::OnFlagOnly);
    assert!(!on_flag.should_run_critic(false, 0.0));
    assert!(on_flag.should_run_critic(true, 0.99));

    // SamplePct normal range
    let sample_25 = contract_with_policy(CriticPolicy::SamplePct { pct: 0.25 });
    assert!(sample_25.should_run_critic(false, 0.0));
    assert!(sample_25.should_run_critic(false, 0.249));
    assert!(!sample_25.should_run_critic(false, 0.25));
    assert!(!sample_25.should_run_critic(false, 0.9));
    // Flagged always runs even if sample_roll >= pct
    assert!(sample_25.should_run_critic(true, 0.99));

    // SamplePct clamping (< 0.0 clamps to 0.0, > 1.0 clamps to 1.0)
    let sample_neg = contract_with_policy(CriticPolicy::SamplePct { pct: -0.5 });
    assert!(!sample_neg.should_run_critic(false, 0.0));
    assert!(sample_neg.should_run_critic(true, 0.5));

    let sample_over = contract_with_policy(CriticPolicy::SamplePct { pct: 1.75 });
    assert!(sample_over.should_run_critic(false, 0.999));
    assert!(!sample_over.should_run_critic(false, 1.0));

    // Escalate severity mapping
    assert_eq!(never.escalate_severity(), Severity::High);
    let mut c = contract_with_policy(CriticPolicy::OnFlagOnly);
    c.risk_tier = RiskTier::Low;
    assert_eq!(c.escalate_severity(), Severity::Low);
    c.risk_tier = RiskTier::Medium;
    assert_eq!(c.escalate_severity(), Severity::Medium);
    c.risk_tier = RiskTier::Critical;
    assert_eq!(c.escalate_severity(), Severity::Critical);
}

#[test]
fn role_scope_satisfies_parse_and_display() {
    let all = [
        RoleScope::Ingest,
        RoleScope::Sync,
        RoleScope::Operator,
        RoleScope::Engineer,
        RoleScope::Admin,
    ];

    // Parse, as_str, Display, and serde snake_case consistency
    for scope in all {
        let s = scope.as_str();
        assert_eq!(scope.to_string(), s);
        assert_eq!(RoleScope::parse(s), Some(scope));
        let serialized = serde_json::to_string(&scope).unwrap();
        assert_eq!(serialized, format!("\"{s}\""));
        let deserialized: RoleScope = serde_json::from_str(&serialized).unwrap();
        assert_eq!(deserialized, scope);
    }

    assert_eq!(RoleScope::parse(""), None);
    assert_eq!(RoleScope::parse("ADMIN"), None);
    assert_eq!(RoleScope::parse("superuser"), None);

    // Admin satisfies everything
    for req in all {
        assert!(RoleScope::Admin.satisfies(req));
    }

    // Engineer satisfies Engineer and Operator only
    assert!(RoleScope::Engineer.satisfies(RoleScope::Engineer));
    assert!(RoleScope::Engineer.satisfies(RoleScope::Operator));
    assert!(!RoleScope::Engineer.satisfies(RoleScope::Ingest));
    assert!(!RoleScope::Engineer.satisfies(RoleScope::Sync));
    assert!(!RoleScope::Engineer.satisfies(RoleScope::Admin));

    // Operator, Ingest, Sync satisfy only themselves
    for scope in [RoleScope::Operator, RoleScope::Ingest, RoleScope::Sync] {
        for req in all {
            assert_eq!(scope.satisfies(req), scope == req);
        }
    }
}

#[test]
fn severity_and_verdict_status_ordering_and_tier1_worst_status() {
    assert!(Severity::Info < Severity::Low);
    assert!(Severity::Low < Severity::Medium);
    assert!(Severity::Medium < Severity::High);
    assert!(Severity::High < Severity::Critical);
    assert_eq!(Severity::default(), Severity::Medium);

    assert!(VerdictStatus::Healthy < VerdictStatus::Caveat);
    assert!(VerdictStatus::Caveat < VerdictStatus::SilentFailure);

    assert_eq!(VerdictStatus::Healthy.badge(), "Verified");
    assert_eq!(VerdictStatus::Caveat.badge(), "Needs review");
    assert_eq!(
        VerdictStatus::SilentFailure.badge(),
        "Silent Failure Detected"
    );

    // Tier1Result::healthy and worst_status
    let healthy = Tier1Result::healthy();
    assert_eq!(healthy.worst_status(), VerdictStatus::Healthy);
    assert!(!healthy.should_escalate_to_critic);

    let caveat = Tier1Result {
        coverage: None,
        findings: vec![Finding {
            code: FailureCode::BaselineVolumeDrop,
            severity: Severity::Medium,
            confidence: 0.72,
            message: "Output below median".to_string(),
            span_ids: vec![],
            evidence: json!({}),
        }],
        baseline_snapshot: None,
        should_escalate_to_critic: true,
    };
    assert_eq!(caveat.worst_status(), VerdictStatus::Caveat);

    let silent_failure = Tier1Result {
        coverage: None,
        findings: vec![
            Finding {
                code: FailureCode::BaselineVolumeDrop,
                severity: Severity::Low,
                confidence: 0.6,
                message: "Minor drop".to_string(),
                span_ids: vec![],
                evidence: json!({}),
            },
            Finding {
                code: FailureCode::SwallowedToolError,
                severity: Severity::High,
                confidence: 0.95,
                message: "Tool returned 429 but run succeeded".to_string(),
                span_ids: vec!["tool-1".to_string()],
                evidence: json!({ "http_status": 429 }),
            },
        ],
        baseline_snapshot: None,
        should_escalate_to_critic: true,
    };
    assert_eq!(silent_failure.worst_status(), VerdictStatus::SilentFailure);
}

#[test]
fn failure_code_serde_screaming_snake_case_as_str_and_operator_label() {
    let cases = [
        (
            FailureCode::SilentPaginationTruncation,
            "SILENT_PAGINATION_TRUNCATION",
            "Incomplete results",
        ),
        (
            FailureCode::SwallowedToolError,
            "SWALLOWED_TOOL_ERROR",
            "Hidden tool error",
        ),
        (
            FailureCode::BaselineVolumeDrop,
            "BASELINE_VOLUME_DROP",
            "Unexpectedly low output",
        ),
        (
            FailureCode::SemanticConstraintDrift,
            "SEMANTIC_CONSTRAINT_DRIFT",
            "Missed a requirement",
        ),
        (
            FailureCode::ContractInvariantViolation,
            "CONTRACT_INVARIANT_VIOLATION",
            "Broke a stated rule",
        ),
        (
            FailureCode::ZeroResultAnomaly,
            "ZERO_RESULT_ANOMALY",
            "Empty when it shouldn't be",
        ),
        (
            FailureCode::PrematureTermination,
            "PREMATURE_TERMINATION",
            "Stopped too early",
        ),
        (FailureCode::Unknown, "UNKNOWN", "Possible silent failure"),
    ];

    for (code, expected_str, expected_label) in cases {
        assert_eq!(code.as_str(), expected_str);
        assert_eq!(code.operator_label(), expected_label);

        let json_str = serde_json::to_string(&code).unwrap();
        assert_eq!(json_str, format!("\"{expected_str}\""));

        let decoded: FailureCode = serde_json::from_str(&json_str).unwrap();
        assert_eq!(decoded, code);
    }
}

#[test]
fn dto_and_analyzed_run_serde_round_trips() {
    let t0 = Utc.with_ymd_and_hms(2026, 12, 9, 13, 0, 0).unwrap();
    let t1 = t0 + Duration::milliseconds(3400);
    let identity = sample_identity();

    let mut unredacted = UnredactedRun::new(identity.clone());
    unredacted.started_at = t0;
    unredacted.ended_at = t1;
    unredacted.output_item_count = Some(3);
    unredacted.token_count = Some(1420);
    let run_id = unredacted.id;

    let mut tool_span = make_span("span-tool-429", SpanKind::Tool, SpanStatus::Error);
    tool_span.error = Some(SpanError {
        message: "HTTP status 429".to_string(),
        code: Some("rate_limit".to_string()),
        http_status: Some(429),
    });

    let redaction_summary = RedactionSummary {
        secrets_scrubbed: 4,
        categories: vec!["bearer_token".to_string()],
        stages: vec!["local_scrub".to_string()],
        ..Default::default()
    };

    let redacted_run = RedactedRun::from_scrubbed(
        unredacted,
        vec![tool_span],
        json!({ "leads": [1, 2, 3] }),
        Map::new(),
        Some("Find 50 leads".to_string()),
        redaction_summary.clone(),
    );

    let baseline = BaselineSnapshot {
        metric: "output_item_count".to_string(),
        observed: 3.0,
        median: 50.0,
        mad: 4.0,
        modified_z: -7.92,
        sample_size: 20,
    };

    let finding = Finding {
        code: FailureCode::SwallowedToolError,
        severity: Severity::High,
        confidence: 0.94,
        message: "CRM search returned HTTP 429".to_string(),
        span_ids: vec!["span-tool-429".to_string()],
        evidence: json!({ "http_status": 429 }),
    };

    let critic = CriticVerdict {
        status: VerdictStatus::SilentFailure,
        failure_codes: vec![
            FailureCode::SwallowedToolError,
            FailureCode::BaselineVolumeDrop,
        ],
        confidence: 0.96,
        operator_summary: "Only 3 of ~50 expected leads returned due to a hidden API rate limit."
            .to_string(),
        engineering_diagnosis: "Tool span span-tool-429 received HTTP 429 without retry/backoff."
            .to_string(),
        offending_span_ids: vec!["span-tool-429".to_string()],
        provider: "openai/gpt-4o-mini".to_string(),
    };

    let analyzed = AnalyzedRun {
        run: redacted_run,
        tier1: Tier1Result {
            coverage: None,
            findings: vec![finding.clone()],
            baseline_snapshot: Some(baseline.clone()),
            should_escalate_to_critic: true,
        },
        critic: Some(critic.clone()),
        report: RunReport {
            run_id,
            status: VerdictStatus::SilentFailure,
            operator: OperatorReport {
                badge: VerdictStatus::SilentFailure.badge().to_string(),
                what_happened: "A tool hit a rate limit and stopped returning leads.".to_string(),
                impact: "Lead list is 94% smaller than normal.".to_string(),
                next_step: "Re-run after waiting 60 seconds or check API quota.".to_string(),
            },
            engineering: EngineeringReport {
                failure_codes: vec![
                    FailureCode::SwallowedToolError,
                    FailureCode::BaselineVolumeDrop,
                ],
                severity: Severity::High,
                confidence: 0.96,
                evidence_summary: "HTTP 429 on span-tool-429; output 3 vs median 50".to_string(),
                span_ids: vec!["span-tool-429".to_string()],
                baseline: Some(baseline),
                tier1_findings: vec![finding],
                critic: Some(critic),
                redaction_summary,
                identity: identity.clone(),
            },
            generated_at: t1,
        },
    };

    // 1. AnalyzedRun round-trip
    let analyzed_json = serde_json::to_string(&analyzed).unwrap();
    let analyzed_back: AnalyzedRun = serde_json::from_str(&analyzed_json).unwrap();
    assert_eq!(analyzed_back, analyzed);

    // 2. SyncBatch round-trip
    let sync_batch = SyncBatch {
        source_host_id: "macbook-pro-01".to_string(),
        source_user_id: "alice".to_string(),
        department_id: "sales-ops".to_string(),
        bundles: vec![SyncBundle {
            analyzed: analyzed.clone(),
            feedback: vec![RunFeedback {
                run_id,
                kind: FeedbackKind::ConfirmFailure,
                note: Some("Confirmed missing leads".to_string()),
                actor: "alice".to_string(),
                created_at: t1,
            }],
        }],
    };
    let batch_json = serde_json::to_string(&sync_batch).unwrap();
    let batch_back: SyncBatch = serde_json::from_str(&batch_json).unwrap();
    assert_eq!(batch_back, sync_batch);

    // 3. AuditEvent round-trip
    let audit = AuditEvent {
        id: Uuid::new_v4(),
        seq: 42,
        timestamp: t1,
        actor: "alice".to_string(),
        department_id: Some("sales-ops".to_string()),
        action: "run.ingested".to_string(),
        resource_type: "run".to_string(),
        resource_id: run_id.to_string(),
        details: json!({ "verdict": "silent_failure", "secrets_scrubbed": 4 }),
        prev_hash: "00000000000000000000000000000000".to_string(),
        hash: "abcdef0123456789abcdef0123456789".to_string(),
    };
    let audit_json = serde_json::to_string(&audit).unwrap();
    let audit_back: AuditEvent = serde_json::from_str(&audit_json).unwrap();
    assert_eq!(audit_back, audit);

    // 4. RunSummary round-trip
    let run_summary = RunSummary {
        run_id,
        identity: identity.clone(),
        started_at: t0,
        ended_at: t1,
        duration_ms: 3400,
        run_status: RunStatus::Ok,
        verdict_status: VerdictStatus::SilentFailure,
        badge: VerdictStatus::SilentFailure.badge().to_string(),
        operator_what_happened: "A tool hit a rate limit.".to_string(),
        failure_codes: vec![
            FailureCode::SwallowedToolError,
            FailureCode::BaselineVolumeDrop,
        ],
        severity: Severity::High,
        confidence: 0.96,
        output_item_count: Some(3),
        secrets_scrubbed: 4,
        has_critic: true,
        feedback_count: 1,
        coverage: Some(RunCoverage {
            tool_calls: 5,
            inspected: 3,
            skipped_workspace: 1,
            without_result: 1,
            closing_message_captured: true,
            volume_baseline_applied: false,
            mission_rules_not_checked: vec![],
            ..RunCoverage::default()
        }),
        sample: false,
    };
    let summary_json = serde_json::to_string(&run_summary).unwrap();
    let summary_back: RunSummary = serde_json::from_str(&summary_json).unwrap();
    assert_eq!(summary_back, run_summary);
    let summary_value: serde_json::Value = serde_json::from_str(&summary_json).unwrap();
    assert_eq!(summary_value["coverage"]["inspected"], 3);

    // A run recorded before coverage was counted has no `coverage` field at all, and a
    // summary from an older server without the field still reads.
    let old_summary = RunSummary {
        coverage: None,
        sample: false,
        ..run_summary.clone()
    };
    let old_json = serde_json::to_value(&old_summary).unwrap();
    assert!(old_json.get("coverage").is_none());
    let old_back: RunSummary = serde_json::from_value(old_json).unwrap();
    assert_eq!(old_back.coverage, None);

    // 5. FleetSummary round-trip
    let fleet = FleetSummary {
        total_runs: 100,
        healthy_runs: 85,
        verified_runs: 70,
        nothing_to_check_runs: 15,
        caveat_runs: 10,
        silent_failure_runs: 5,
        total_secrets_scrubbed: 37,
        unique_agents: 4,
        unique_hosts: 8,
        local_runs: 60,
        cloud_runs: 25,
        hub_synced_runs: 15,
        top_failure_codes: vec![
            FailureCodeCount {
                code: FailureCode::SwallowedToolError,
                count: 3,
            },
            FailureCodeCount {
                code: FailureCode::SilentPaginationTruncation,
                count: 2,
            },
        ],
        agents: vec![AgentFleetSummary {
            agent_id: "lead-finder".to_string(),
            department_id: "sales-ops".to_string(),
            sample: false,
            deployment_modes: vec![DeploymentMode::Local, DeploymentMode::HubSynced],
            hosts: vec!["macbook-pro-01".to_string()],
            total_runs: 40,
            healthy_runs: 35,
            verified_runs: 30,
            nothing_to_check_runs: 5,
            caveat_runs: 2,
            silent_failure_runs: 3,
            secrets_scrubbed: 12,
            avg_output_count: Some(44.5),
            last_seen_at: t1,
        }],
    };
    let fleet_json = serde_json::to_string(&fleet).unwrap();
    let fleet_back: FleetSummary = serde_json::from_str(&fleet_json).unwrap();
    assert_eq!(fleet_back, fleet);

    // A summary from an older server has no split: the two new counts read as zero.
    let mut old_fleet = serde_json::to_value(&fleet).unwrap();
    old_fleet.as_object_mut().unwrap().remove("verified_runs");
    old_fleet.as_object_mut().unwrap().remove("nothing_to_check_runs");
    let old_fleet_back: FleetSummary = serde_json::from_value(old_fleet).unwrap();
    assert_eq!(old_fleet_back.healthy_runs, 85);
    assert_eq!(old_fleet_back.verified_runs, 0);
    assert_eq!(old_fleet_back.nothing_to_check_runs, 0);

    // 6. Auxiliary DTO round-trips (BaselineSample, OutboxItem, ApiKeyRecord, RunFilter)
    let sample = BaselineSample {
        output_item_count: Some(50),
        tool_call_count: 4,
        duration_ms: 2100,
        token_count: Some(1500),
    };
    assert_eq!(
        serde_json::from_str::<BaselineSample>(&serde_json::to_string(&sample).unwrap()).unwrap(),
        sample
    );

    let outbox = OutboxItem {
        id: Uuid::new_v4(),
        run_id,
        payload_json: batch_json,
        attempts: 1,
        last_error: Some("hub unreachable".to_string()),
        created_at: t0,
        synced_at: None,
    };
    assert_eq!(
        serde_json::from_str::<OutboxItem>(&serde_json::to_string(&outbox).unwrap()).unwrap(),
        outbox
    );

    let api_key = ApiKeyRecord {
        id: Uuid::new_v4(),
        name: "sales-local-companion".to_string(),
        key_hash: "sha256:deadbeef".to_string(),
        department_id: Some("sales-ops".to_string()),
        scopes: vec![RoleScope::Ingest, RoleScope::Sync],
        created_at: t0,
        revoked_at: None,
    };
    assert_eq!(
        serde_json::from_str::<ApiKeyRecord>(&serde_json::to_string(&api_key).unwrap()).unwrap(),
        api_key
    );

    let filter = RunFilter {
        department_id: Some("sales-ops".to_string()),
        deployment_mode: Some(DeploymentMode::HubSynced),
        status: Some(VerdictStatus::SilentFailure),
        limit: Some(50),
        ..RunFilter::default()
    };
    assert_eq!(
        serde_json::from_str::<RunFilter>(&serde_json::to_string(&filter).unwrap()).unwrap(),
        filter
    );
}

#[test]
fn the_sample_mark_is_written_out_and_never_read_in() {
    let unredacted = UnredactedRun::new(RunIdentity::local("local", "sample", fm_core::SAMPLE_AGENT_ID));
    let mut run = RedactedRun::from_scrubbed(
        unredacted,
        vec![],
        json!("done"),
        Map::new(),
        None,
        RedactionSummary::default(),
    );

    // A run that is not a sample says nothing about samples when it is written out.
    assert!(!run.is_sample());
    let plain = serde_json::to_value(&run).unwrap();
    assert!(plain.get("sample").is_none());

    // A sample says so wherever it is written out.
    run.mark_as_sample();
    let marked = serde_json::to_value(&run).unwrap();
    assert_eq!(marked["sample"], true);

    // Nothing that is read in can carry the mark: not a run, not a run inside a sync
    // bundle, and not a run that claims it in its attributes.
    let read: RedactedRun = serde_json::from_value(marked.clone()).unwrap();
    assert!(!read.is_sample());
    let mut claiming = marked.clone();
    claiming["attributes"] = json!({ "sample": true, "is_sample": true });
    let read: RedactedRun = serde_json::from_value(claiming.clone()).unwrap();
    assert!(!read.is_sample());
    let sent: UnredactedRun = serde_json::from_value(claiming).unwrap();
    assert!(serde_json::to_value(&sent).unwrap().get("sample").is_none());

    // A copy made inside the server keeps the mark. Scrubbing a run again is one.
    let again = RedactedRun::from_rescrubbed(
        run,
        vec![],
        json!("done"),
        Map::new(),
        None,
        RedactionSummary::default(),
    );
    assert!(again.is_sample());

    // The words at the start of a sample's report are taken off a report that is not one.
    let labelled = format!("{} The agent hid a failed page.", fm_core::SAMPLE_RUN_LABEL);
    assert_eq!(fm_core::without_sample_label(&labelled), "The agent hid a failed page.");
    assert_eq!(fm_core::without_sample_label("Nothing looked wrong."), "Nothing looked wrong.");
}
