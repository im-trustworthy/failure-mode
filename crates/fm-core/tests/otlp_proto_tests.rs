use std::io::Write;

use flate2::write::GzEncoder;
use flate2::Compression;
use fm_core::{
    decode_otlp_payload, encode_otlp_protobuf, normalize_otlp_traces, ProtoAnyValue,
    ProtoExportTraceServiceRequest, ProtoKeyValue, ProtoResource, ProtoResourceSpans,
    ProtoScopeSpans, ProtoSpan, ProtoStatus, ProtoValue, SpanKind, SpanStatus,
};

fn kv_str(k: &str, v: &str) -> ProtoKeyValue {
    ProtoKeyValue {
        key: k.to_string(),
        value: Some(ProtoAnyValue {
            value: Some(ProtoValue::StringValue(v.to_string())),
        }),
    }
}

fn kv_int(k: &str, v: i64) -> ProtoKeyValue {
    ProtoKeyValue {
        key: k.to_string(),
        value: Some(ProtoAnyValue {
            value: Some(ProtoValue::IntValue(v)),
        }),
    }
}

fn sample_proto_request() -> ProtoExportTraceServiceRequest {
    ProtoExportTraceServiceRequest {
        resource_spans: vec![ProtoResourceSpans {
            resource: Some(ProtoResource {
                attributes: vec![
                    kv_str("service.name", "claude-code-agent"),
                    kv_str("service.namespace", "engineering"),
                    kv_str("host.name", "dev-macbook"),
                ],
                dropped_attributes_count: 0,
            }),
            scope_spans: vec![ProtoScopeSpans {
                scope: None,
                spans: vec![
                    ProtoSpan {
                        trace_id: vec![
                            0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b,
                            0x0c, 0x0d, 0x0e, 0x0f, 0x10,
                        ],
                        span_id: vec![0xaa, 0xbb, 0xcc, 0xdd, 0x00, 0x00, 0x00, 0x01],
                        trace_state: String::new(),
                        parent_span_id: vec![],
                        name: "agent.run".to_string(),
                        kind: 1,
                        start_time_unix_nano: 1_760_000_000_000_000_000,
                        end_time_unix_nano: 1_760_000_002_000_000_000,
                        attributes: vec![
                            kv_str("gen_ai.request.model", "claude-sonnet-4-5"),
                            kv_int("gen_ai.usage.input_tokens", 1200),
                            kv_int("gen_ai.usage.output_tokens", 350),
                        ],
                        events: vec![],
                        status: Some(ProtoStatus {
                            message: String::new(),
                            code: 1, // OK
                        }),
                    },
                    ProtoSpan {
                        trace_id: vec![
                            0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b,
                            0x0c, 0x0d, 0x0e, 0x0f, 0x10,
                        ],
                        span_id: vec![0xaa, 0xbb, 0xcc, 0xdd, 0x00, 0x00, 0x00, 0x02],
                        trace_state: String::new(),
                        parent_span_id: vec![0xaa, 0xbb, 0xcc, 0xdd, 0x00, 0x00, 0x00, 0x01],
                        name: "tool.crm_search".to_string(),
                        kind: 3,
                        start_time_unix_nano: 1_760_000_000_500_000_000,
                        end_time_unix_nano: 1_760_000_001_000_000_000,
                        attributes: vec![
                            kv_str("gen_ai.tool.name", "crm.search"),
                            kv_int("http.response.status_code", 429),
                        ],
                        events: vec![],
                        status: Some(ProtoStatus {
                            message: "Rate limit exceeded on page 2".to_string(),
                            code: 2, // ERROR
                        }),
                    },
                ],
                schema_url: String::new(),
            }],
            schema_url: String::new(),
        }],
    }
}

#[test]
fn decodes_raw_otlp_protobuf_and_normalizes_spans() {
    let bytes = encode_otlp_protobuf(&sample_proto_request());
    let decoded = decode_otlp_payload(&bytes, Some("application/x-protobuf"), None)
        .expect("protobuf decode should succeed");
    let runs = normalize_otlp_traces(decoded, Some("fallback")).expect("normalize should succeed");
    assert_eq!(runs.len(), 1);

    let run = &runs[0];
    assert_eq!(run.identity.agent_id, "claude-code-agent");
    assert_eq!(run.identity.department_id, "engineering");
    assert_eq!(run.identity.model.as_deref(), Some("claude-sonnet-4-5"));
    assert_eq!(run.token_count, Some(1550));
    assert_eq!(run.spans.len(), 2);

    let tool_span = run
        .spans
        .iter()
        .find(|s| s.kind == SpanKind::Tool)
        .expect("tool span should exist");
    assert_eq!(tool_span.status, SpanStatus::Error);
    assert_eq!(
        tool_span.error.as_ref().and_then(|e| e.http_status),
        Some(429)
    );
}

#[test]
fn decodes_gzip_compressed_otlp_protobuf_with_auto_detection() {
    let proto_bytes = encode_otlp_protobuf(&sample_proto_request());
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(&proto_bytes).unwrap();
    let gz_bytes = encoder.finish().unwrap();

    // Even without Content-Type or Content-Encoding headers, magic gzip bytes + non-JSON detection work.
    let decoded = decode_otlp_payload(&gz_bytes, None, None)
        .expect("gzip + protobuf auto-detection should succeed");
    let runs = normalize_otlp_traces(decoded, None).expect("normalize should succeed");
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].spans.len(), 2);
}

#[test]
fn decodes_gzip_compressed_otlp_json() {
    let json_payload = serde_json::json!({
        "resourceSpans": [{
            "resource": {
                "attributes": [{ "key": "service.name", "value": { "stringValue": "gzip-json-agent" } }]
            },
            "scopeSpans": [{
                "spans": [{
                    "traceId": "0102030405060708090a0b0c0d0e0f10",
                    "spanId": "1111222233334444",
                    "name": "tool.fetch",
                    "attributes": [{ "key": "gen_ai.tool.name", "value": { "stringValue": "fetch" } }]
                }]
            }]
        }]
    });
    let raw = serde_json::to_vec(&json_payload).unwrap();
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(&raw).unwrap();
    let gz_bytes = encoder.finish().unwrap();

    let decoded = decode_otlp_payload(&gz_bytes, Some("application/json"), Some("gzip"))
        .expect("gzip JSON decode should succeed");
    let runs = normalize_otlp_traces(decoded, Some("sales")).unwrap();
    assert_eq!(runs[0].identity.agent_id, "gzip-json-agent");
    assert_eq!(runs[0].identity.department_id, "sales");
}
