//! Official OpenTelemetry OTLP/HTTP v1 Protobuf (`ExportTraceServiceRequest`) wire decoding
//! plus bounded `gzip` decompression.
//!
//! Wire field tags match `opentelemetry/proto/collector/trace/v1/trace_service.proto`,
//! `opentelemetry/proto/trace/v1/trace.proto`, `opentelemetry/proto/resource/v1/resource.proto`,
//! and `opentelemetry/proto/common/v1/common.proto`.

use std::io::Read;

use flate2::read::GzDecoder;
use prost::Message;
use serde_json::Value;

use crate::{
    OtlpAnyValue, OtlpArrayValue, OtlpError, OtlpEvent, OtlpExportTraceRequest,
    OtlpInstrumentationScope, OtlpKeyValue, OtlpKvListValue, OtlpResource, OtlpResourceSpans,
    OtlpScopeSpans, OtlpSpan, OtlpStatus,
};

/// Maximum decompressed OTLP payload size (16 MiB) to guard against gzip zip-bomb DoS.
pub const MAX_OTLP_DECOMPRESSED_BYTES: usize = 16 * 1024 * 1024;

#[derive(Clone, PartialEq, Message)]
pub struct ProtoExportTraceServiceRequest {
    #[prost(message, repeated, tag = "1")]
    pub resource_spans: Vec<ProtoResourceSpans>,
}

#[derive(Clone, PartialEq, Message)]
pub struct ProtoResourceSpans {
    #[prost(message, optional, tag = "1")]
    pub resource: Option<ProtoResource>,
    #[prost(message, repeated, tag = "2")]
    pub scope_spans: Vec<ProtoScopeSpans>,
    #[prost(string, tag = "3")]
    pub schema_url: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct ProtoResource {
    #[prost(message, repeated, tag = "1")]
    pub attributes: Vec<ProtoKeyValue>,
    #[prost(uint32, tag = "2")]
    pub dropped_attributes_count: u32,
}

#[derive(Clone, PartialEq, Message)]
pub struct ProtoScopeSpans {
    #[prost(message, optional, tag = "1")]
    pub scope: Option<ProtoInstrumentationScope>,
    #[prost(message, repeated, tag = "2")]
    pub spans: Vec<ProtoSpan>,
    #[prost(string, tag = "3")]
    pub schema_url: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct ProtoInstrumentationScope {
    #[prost(string, tag = "1")]
    pub name: String,
    #[prost(string, tag = "2")]
    pub version: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct ProtoSpan {
    #[prost(bytes = "vec", tag = "1")]
    pub trace_id: Vec<u8>,
    #[prost(bytes = "vec", tag = "2")]
    pub span_id: Vec<u8>,
    #[prost(string, tag = "3")]
    pub trace_state: String,
    #[prost(bytes = "vec", tag = "4")]
    pub parent_span_id: Vec<u8>,
    #[prost(string, tag = "5")]
    pub name: String,
    #[prost(int32, tag = "6")]
    pub kind: i32,
    #[prost(fixed64, tag = "7")]
    pub start_time_unix_nano: u64,
    #[prost(fixed64, tag = "8")]
    pub end_time_unix_nano: u64,
    #[prost(message, repeated, tag = "9")]
    pub attributes: Vec<ProtoKeyValue>,
    #[prost(message, repeated, tag = "11")]
    pub events: Vec<ProtoEvent>,
    #[prost(message, optional, tag = "15")]
    pub status: Option<ProtoStatus>,
}

#[derive(Clone, PartialEq, Message)]
pub struct ProtoEvent {
    #[prost(fixed64, tag = "1")]
    pub time_unix_nano: u64,
    #[prost(string, tag = "2")]
    pub name: String,
    #[prost(message, repeated, tag = "3")]
    pub attributes: Vec<ProtoKeyValue>,
}

#[derive(Clone, PartialEq, Message)]
pub struct ProtoStatus {
    #[prost(string, tag = "2")]
    pub message: String,
    #[prost(int32, tag = "3")]
    pub code: i32,
}

#[derive(Clone, PartialEq, Message)]
pub struct ProtoKeyValue {
    #[prost(string, tag = "1")]
    pub key: String,
    #[prost(message, optional, tag = "2")]
    pub value: Option<ProtoAnyValue>,
}

#[derive(Clone, PartialEq, Message)]
pub struct ProtoAnyValue {
    #[prost(oneof = "ProtoValue", tags = "1, 2, 3, 4, 5, 6, 7")]
    pub value: Option<ProtoValue>,
}

#[derive(Clone, PartialEq, prost::Oneof)]
pub enum ProtoValue {
    #[prost(string, tag = "1")]
    StringValue(String),
    #[prost(bool, tag = "2")]
    BoolValue(bool),
    #[prost(int64, tag = "3")]
    IntValue(i64),
    #[prost(double, tag = "4")]
    DoubleValue(f64),
    #[prost(message, tag = "5")]
    ArrayValue(ProtoArrayValue),
    #[prost(message, tag = "6")]
    KvlistValue(ProtoKeyValueList),
    #[prost(bytes, tag = "7")]
    BytesValue(Vec<u8>),
}

#[derive(Clone, PartialEq, Message)]
pub struct ProtoArrayValue {
    #[prost(message, repeated, tag = "1")]
    pub values: Vec<ProtoAnyValue>,
}

#[derive(Clone, PartialEq, Message)]
pub struct ProtoKeyValueList {
    #[prost(message, repeated, tag = "1")]
    pub values: Vec<ProtoKeyValue>,
}

impl From<ProtoExportTraceServiceRequest> for OtlpExportTraceRequest {
    fn from(proto: ProtoExportTraceServiceRequest) -> Self {
        Self {
            resource_spans: proto.resource_spans.into_iter().map(Into::into).collect(),
        }
    }
}

impl From<ProtoResourceSpans> for OtlpResourceSpans {
    fn from(rs: ProtoResourceSpans) -> Self {
        Self {
            resource: rs.resource.map(|r| OtlpResource {
                attributes: r.attributes.into_iter().map(Into::into).collect(),
            }),
            scope_spans: rs.scope_spans.into_iter().map(Into::into).collect(),
        }
    }
}

impl From<ProtoScopeSpans> for OtlpScopeSpans {
    fn from(ss: ProtoScopeSpans) -> Self {
        Self {
            scope: ss.scope.map(|s| OtlpInstrumentationScope {
                name: s.name,
                version: (!s.version.is_empty()).then_some(s.version),
            }),
            spans: ss.spans.into_iter().map(Into::into).collect(),
        }
    }
}

impl From<ProtoSpan> for OtlpSpan {
    fn from(s: ProtoSpan) -> Self {
        let trace_id = if s.trace_id.is_empty() {
            String::new()
        } else {
            hex::encode(&s.trace_id)
        };
        let span_id = if s.span_id.is_empty() {
            String::new()
        } else {
            hex::encode(&s.span_id)
        };
        let parent_span_id = if s.parent_span_id.is_empty() {
            None
        } else {
            Some(hex::encode(&s.parent_span_id))
        };

        Self {
            trace_id,
            span_id,
            parent_span_id,
            name: s.name,
            kind: (s.kind != 0).then_some(Value::from(s.kind)),
            start_time_unix_nano: (s.start_time_unix_nano != 0)
                .then_some(Value::from(s.start_time_unix_nano)),
            end_time_unix_nano: (s.end_time_unix_nano != 0)
                .then_some(Value::from(s.end_time_unix_nano)),
            attributes: s.attributes.into_iter().map(Into::into).collect(),
            events: s
                .events
                .into_iter()
                .map(|e| OtlpEvent {
                    name: e.name,
                    time_unix_nano: (e.time_unix_nano != 0)
                        .then_some(Value::from(e.time_unix_nano)),
                    attributes: e.attributes.into_iter().map(Into::into).collect(),
                })
                .collect(),
            status: s.status.map(|st| OtlpStatus {
                code: Some(Value::from(st.code)),
                message: (!st.message.is_empty()).then_some(st.message),
            }),
        }
    }
}

impl From<ProtoKeyValue> for OtlpKeyValue {
    fn from(kv: ProtoKeyValue) -> Self {
        Self {
            key: kv.key,
            value: kv.value.map(Into::into).unwrap_or_default(),
        }
    }
}

impl From<ProtoAnyValue> for OtlpAnyValue {
    fn from(av: ProtoAnyValue) -> Self {
        let mut out = OtlpAnyValue::default();
        match av.value {
            Some(ProtoValue::StringValue(s)) => out.string_value = Some(s),
            Some(ProtoValue::BoolValue(b)) => out.bool_value = Some(b),
            Some(ProtoValue::IntValue(i)) => out.int_value = Some(Value::from(i)),
            Some(ProtoValue::DoubleValue(d)) => out.double_value = Some(d),
            Some(ProtoValue::ArrayValue(arr)) => {
                out.array_value = Some(OtlpArrayValue {
                    values: arr.values.into_iter().map(Into::into).collect(),
                });
            }
            Some(ProtoValue::KvlistValue(kv)) => {
                out.kvlist_value = Some(OtlpKvListValue {
                    values: kv.values.into_iter().map(Into::into).collect(),
                });
            }
            Some(ProtoValue::BytesValue(b)) => {
                out.string_value = Some(hex::encode(b));
            }
            None => {}
        }
        out
    }
}

/// Decodes an OTLP/HTTP trace request supporting:
/// - `Content-Encoding: gzip` (with strict bounded decompression cap)
/// - `Content-Type: application/x-protobuf` / `application/protobuf`
/// - `Content-Type: application/json` (or auto-detected JSON vs. Protobuf if header omitted)
pub fn decode_otlp_payload(
    raw_bytes: &[u8],
    content_type: Option<&str>,
    content_encoding: Option<&str>,
) -> Result<OtlpExportTraceRequest, OtlpError> {
    if raw_bytes.is_empty() {
        return Err(OtlpError::EmptyPayload);
    }

    let is_gzip = content_encoding
        .map(|enc| enc.to_ascii_lowercase().contains("gzip"))
        .unwrap_or(false)
        || (raw_bytes.len() >= 2 && raw_bytes[0] == 0x1f && raw_bytes[1] == 0x8b);

    let decompressed_owned;
    let payload_bytes: &[u8] = if is_gzip {
        let decoder = GzDecoder::new(raw_bytes);
        let mut limited = decoder.take((MAX_OTLP_DECOMPRESSED_BYTES + 1) as u64);
        let mut buf = Vec::new();
        limited
            .read_to_end(&mut buf)
            .map_err(|e| OtlpError::Parse(format!("failed to decompress gzip OTLP body: {e}")))?;
        if buf.len() > MAX_OTLP_DECOMPRESSED_BYTES {
            return Err(OtlpError::Parse(format!(
                "decompressed OTLP body exceeds maximum allowed size ({MAX_OTLP_DECOMPRESSED_BYTES} bytes)"
            )));
        }
        decompressed_owned = buf;
        &decompressed_owned
    } else {
        if raw_bytes.len() > MAX_OTLP_DECOMPRESSED_BYTES {
            return Err(OtlpError::Parse(format!(
                "OTLP body exceeds maximum allowed size ({MAX_OTLP_DECOMPRESSED_BYTES} bytes)"
            )));
        }
        raw_bytes
    };

    let ct_lower = content_type
        .map(|s| s.split(';').next().unwrap_or("").trim().to_ascii_lowercase())
        .unwrap_or_default();

    let is_protobuf = match ct_lower.as_str() {
        "application/x-protobuf" | "application/protobuf" | "application/octet-stream" => true,
        "application/json" | "text/json" => false,
        _ => {
            // Auto-detect: JSON payloads begin with `{` after optional UTF-8 whitespace.
            let first_non_ws = payload_bytes.iter().find(|b| !b.is_ascii_whitespace()).copied();
            first_non_ws != Some(b'{')
        }
    };

    if is_protobuf {
        let proto = ProtoExportTraceServiceRequest::decode(payload_bytes)
            .map_err(|e| OtlpError::Parse(format!("invalid OTLP protobuf: {e}")))?;
        Ok(proto.into())
    } else {
        serde_json::from_slice::<OtlpExportTraceRequest>(payload_bytes)
            .map_err(|e| OtlpError::Parse(format!("invalid OTLP JSON: {e}")))
    }
}

/// Encode an `OtlpExportTraceRequest` into Protobuf wire bytes (convenience helper for tests & clients).
pub fn encode_otlp_protobuf(proto: &ProtoExportTraceServiceRequest) -> Vec<u8> {
    proto.encode_to_vec()
}
