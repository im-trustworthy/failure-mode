use std::collections::BTreeMap;

use chrono::{DateTime, TimeZone, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use thiserror::Error;
use uuid::Uuid;

use crate::toolview::{assistant_message_text, is_chat_message_list};
use crate::{DeploymentMode, RunIdentity, RunStatus, Span, SpanError, SpanKind, SpanStatus, UnredactedRun};

#[derive(Debug, Error)]
pub enum OtlpError {
    #[error("failed to parse OTLP trace payload: {0}")]
    Parse(String),
    #[error("OTLP payload contained no spans")]
    EmptyPayload,
}

/// Subset of the OpenTelemetry OTLP/HTTP JSON `ExportTraceServiceRequest` schema.
/// Accepts both camelCase (OTLP JSON standard) and snake_case field names.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct OtlpExportTraceRequest {
    #[serde(default, alias = "resourceSpans")]
    pub resource_spans: Vec<OtlpResourceSpans>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct OtlpResourceSpans {
    #[serde(default)]
    pub resource: Option<OtlpResource>,
    #[serde(default, alias = "scopeSpans")]
    pub scope_spans: Vec<OtlpScopeSpans>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct OtlpResource {
    #[serde(default)]
    pub attributes: Vec<OtlpKeyValue>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct OtlpScopeSpans {
    #[serde(default)]
    pub scope: Option<OtlpInstrumentationScope>,
    #[serde(default)]
    pub spans: Vec<OtlpSpan>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct OtlpInstrumentationScope {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub version: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct OtlpSpan {
    #[serde(default, alias = "traceId")]
    pub trace_id: String,
    #[serde(default, alias = "spanId")]
    pub span_id: String,
    #[serde(default, alias = "parentSpanId")]
    pub parent_span_id: Option<String>,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub kind: Option<Value>,
    #[serde(default, alias = "startTimeUnixNano")]
    pub start_time_unix_nano: Option<Value>,
    #[serde(default, alias = "endTimeUnixNano")]
    pub end_time_unix_nano: Option<Value>,
    #[serde(default)]
    pub attributes: Vec<OtlpKeyValue>,
    #[serde(default)]
    pub events: Vec<OtlpEvent>,
    #[serde(default)]
    pub status: Option<OtlpStatus>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct OtlpEvent {
    #[serde(default)]
    pub name: String,
    #[serde(default, alias = "timeUnixNano")]
    pub time_unix_nano: Option<Value>,
    #[serde(default)]
    pub attributes: Vec<OtlpKeyValue>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct OtlpStatus {
    #[serde(default)]
    pub code: Option<Value>,
    #[serde(default)]
    pub message: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct OtlpKeyValue {
    pub key: String,
    #[serde(default)]
    pub value: OtlpAnyValue,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct OtlpAnyValue {
    #[serde(default, alias = "stringValue")]
    pub string_value: Option<String>,
    #[serde(default, alias = "intValue")]
    pub int_value: Option<Value>,
    #[serde(default, alias = "doubleValue")]
    pub double_value: Option<f64>,
    #[serde(default, alias = "boolValue")]
    pub bool_value: Option<bool>,
    #[serde(default, alias = "arrayValue")]
    pub array_value: Option<OtlpArrayValue>,
    #[serde(default, alias = "kvlistValue")]
    pub kvlist_value: Option<OtlpKvListValue>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct OtlpArrayValue {
    #[serde(default)]
    pub values: Vec<OtlpAnyValue>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct OtlpKvListValue {
    #[serde(default)]
    pub values: Vec<OtlpKeyValue>,
}

impl OtlpAnyValue {
    pub fn into_json(self) -> Value {
        if let Some(s) = self.string_value {
            return Value::String(s);
        }
        if let Some(b) = self.bool_value {
            return Value::Bool(b);
        }
        if let Some(d) = self.double_value {
            return serde_json::Number::from_f64(d)
                .map(Value::Number)
                .unwrap_or(Value::Null);
        }
        if let Some(iv) = self.int_value {
            match iv {
                Value::Number(n) => return Value::Number(n),
                Value::String(s) => {
                    let trimmed = s.trim();
                    if let Ok(parsed) = trimmed.parse::<i64>() {
                        return Value::Number(parsed.into());
                    }
                    if let Ok(parsed) = trimmed.parse::<u64>() {
                        return Value::Number(parsed.into());
                    }
                    return Value::String(s);
                }
                other => return other,
            }
        }
        if let Some(arr) = self.array_value {
            return Value::Array(arr.values.into_iter().map(Self::into_json).collect());
        }
        if let Some(kv) = self.kvlist_value {
            let mut m = Map::new();
            for entry in kv.values {
                m.insert(entry.key, entry.value.into_json());
            }
            return Value::Object(m);
        }
        Value::Null
    }
}

/// Run attribute that says where the run's final output came from: `captured` when the
/// agent's closing message arrived, `tool_output_fallback` when it did not and the last tool
/// output stands in for it.
pub const CLOSING_MESSAGE_ATTR: &str = "failuremode.closing_message";

/// A final answer found on one span, with enough to pick the right one for the whole trace.
struct AnswerCandidate {
    /// The agent's own span outranks one model call inside it.
    from_agent_span: bool,
    ended_at: DateTime<Utc>,
    answer: Value,
}

struct TraceAccumulator {
    resource_attrs: Map<String, Value>,
    spans: Vec<Span>,
    explicit_run_status: Option<RunStatus>,
    explicit_final_output: Option<Value>,
    answers: Vec<AnswerCandidate>,
    tool_results_by_call_id: BTreeMap<String, Value>,
    tool_arguments_by_call_id: BTreeMap<String, Value>,
    output_item_count: Option<u64>,
    token_count: u64,
    has_tokens: bool,
    mission_override: Option<String>,
    model: Option<String>,
}

/// Normalize an OTLP/HTTP JSON trace export payload into one `UnredactedRun` per trace ID.
///
/// Supports OpenTelemetry GenAI semantic conventions (`gen_ai.*`), standard HTTP attributes,
/// and FailureMode attributes (`failuremode.*`).
pub fn normalize_otlp_traces(
    payload: OtlpExportTraceRequest,
    default_department: Option<&str>,
) -> Result<Vec<UnredactedRun>, OtlpError> {
    let mut by_trace: BTreeMap<String, TraceAccumulator> = BTreeMap::new();
    let mut total_spans = 0usize;

    for rs in payload.resource_spans {
        let mut resource_attrs = Map::new();
        if let Some(res) = rs.resource {
            for kv in res.attributes {
                resource_attrs.insert(kv.key, kv.value.into_json());
            }
        }

        for ss in rs.scope_spans {
            for otlp_span in ss.spans {
                total_spans += 1;
                let trace_key = if otlp_span.trace_id.trim().is_empty() {
                    Uuid::new_v4().simple().to_string()
                } else {
                    otlp_span.trace_id.clone()
                };

                let acc = by_trace.entry(trace_key).or_insert_with(|| TraceAccumulator {
                    resource_attrs: resource_attrs.clone(),
                    spans: Vec::new(),
                    explicit_run_status: None,
                    explicit_final_output: None,
                    answers: Vec::new(),
                    tool_results_by_call_id: BTreeMap::new(),
                    tool_arguments_by_call_id: BTreeMap::new(),
                    output_item_count: None,
                    token_count: 0,
                    has_tokens: false,
                    mission_override: None,
                    model: None,
                });

                // Merge any newly seen resource attributes.
                for (k, v) in &resource_attrs {
                    acc.resource_attrs.entry(k.clone()).or_insert_with(|| v.clone());
                }

                let mut attrs = Map::new();
                for kv in otlp_span.attributes {
                    attrs.insert(kv.key, kv.value.into_json());
                }

                // Accumulate GenAI token usage.
                for key in [
                    "gen_ai.usage.input_tokens",
                    "gen_ai.usage.output_tokens",
                    "gen_ai.usage.prompt_tokens",
                    "gen_ai.usage.completion_tokens",
                    "failuremode.token_count",
                ] {
                    if let Some(n) = attrs.get(key).and_then(value_as_u64) {
                        acc.token_count = acc.token_count.saturating_add(n);
                        acc.has_tokens = true;
                    }
                }

                // Extract model if present.
                if acc.model.is_none() {
                    acc.model = get_str(&attrs, "gen_ai.response.model")
                        .or_else(|| get_str(&attrs, "gen_ai.request.model"))
                        .or_else(|| get_str(&acc.resource_attrs, "gen_ai.request.model"));
                }

                // Extract mission override if present on any span.
                if acc.mission_override.is_none() {
                    acc.mission_override = get_str(&attrs, "failuremode.mission")
                        .or_else(|| get_str(&acc.resource_attrs, "failuremode.mission"));
                }

                // Extract explicit run status if set on root/agent span.
                if let Some(rs_str) = get_str(&attrs, "failuremode.run_status") {
                    acc.explicit_run_status = Some(parse_run_status(&rs_str));
                }

                // Extract final output if present; explicit `failuremode.final_output` takes precedence
                // over generic completion attributes on other spans regardless of span arrival order.
                if let Some(out_val) = attrs.get("failuremode.final_output") {
                    acc.explicit_final_output = Some(try_parse_embedded_json(out_val));
                }

                let mut event_attrs: Vec<(String, Map<String, Value>)> = Vec::new();
                for ev in &otlp_span.events {
                    let mut map = Map::new();
                    for kv in &ev.attributes {
                        map.insert(kv.key.clone(), kv.value.clone().into_json());
                    }
                    event_attrs.push((ev.name.clone(), map));
                }

                // Tool calls and their results also travel inside the chat history of the
                // next model call. Keep them so a tool span with no result of its own can
                // be completed below.
                for source in std::iter::once(&attrs).chain(event_attrs.iter().map(|(_, m)| m)) {
                    for key in ["gen_ai.input.messages", "gen_ai.output.messages"] {
                        if let Some(messages) = source.get(key) {
                            collect_tool_parts(
                                &try_parse_embedded_json(messages),
                                &mut acc.tool_results_by_call_id,
                                &mut acc.tool_arguments_by_call_id,
                            );
                        }
                    }
                }
                for (name, map) in &event_attrs {
                    if name == "gen_ai.tool.message" {
                        if let (Some(id), Some(content)) = (get_str(map, "id"), map.get("content")) {
                            acc.tool_results_by_call_id
                                .entry(id)
                                .or_insert_with(|| try_parse_embedded_json(content));
                        }
                    }
                }

                // Extract explicit output item count.
                if let Some(cnt) = attrs
                    .get("failuremode.output_item_count")
                    .and_then(value_as_u64)
                {
                    acc.output_item_count = Some(cnt);
                }

                let started_at = parse_unix_nano(otlp_span.start_time_unix_nano.as_ref())
                    .unwrap_or_else(Utc::now);
                let ended_at = parse_unix_nano(otlp_span.end_time_unix_nano.as_ref())
                    .unwrap_or(started_at);

                let kind = infer_span_kind(&otlp_span.name, &attrs);
                let input = extract_span_io(
                    &attrs,
                    &[
                        "gen_ai.tool.call.arguments",
                        "tool.input",
                        "failuremode.input",
                        "gen_ai.prompt",
                        "input.value",
                    ],
                );
                let output = extract_span_io(
                    &attrs,
                    &[
                        "gen_ai.tool.call.result",
                        "tool.output",
                        "failuremode.output",
                        "output.value",
                    ],
                );

                let http_status = attrs
                    .get("http.response.status_code")
                    .or_else(|| attrs.get("http.status_code"))
                    .and_then(value_as_u64)
                    .and_then(|v| u16::try_from(v).ok());

                let (status, error) =
                    extract_span_status_and_error(otlp_span.status.as_ref(), &otlp_span.events, &attrs, http_status);

                let span_id = if otlp_span.span_id.trim().is_empty() {
                    Uuid::new_v4().simple().to_string()
                } else {
                    otlp_span.span_id
                };
                let parent_id = otlp_span.parent_span_id.filter(|p| {
                    let t = p.trim();
                    !t.is_empty() && t != "0000000000000000"
                });

                let operation = get_str(&attrs, "gen_ai.operation.name")
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                let from_agent_span = parent_id.is_none()
                    || matches!(operation.as_str(), "invoke_agent" | "invoke_workflow");
                if let Some(answer) = span_final_answer(&attrs, &event_attrs) {
                    acc.answers.push(AnswerCandidate {
                        from_agent_span,
                        ended_at,
                        answer,
                    });
                }

                acc.spans.push(Span {
                    id: span_id,
                    parent_id,
                    name: otlp_span.name,
                    kind,
                    started_at,
                    ended_at,
                    status,
                    input,
                    output,
                    attributes: attrs,
                    error,
                });
            }
        }
    }

    if total_spans == 0 {
        return Err(OtlpError::EmptyPayload);
    }

    let mut runs = Vec::with_capacity(by_trace.len());
    for (trace_id, mut acc) in by_trace {
        acc.spans.sort_by_key(|s| s.started_at);

        for span in &mut acc.spans {
            if span.kind != SpanKind::Tool {
                continue;
            }
            let Some(call_id) = get_str(&span.attributes, "gen_ai.tool.call.id") else {
                continue;
            };
            if span.output.is_none() {
                span.output = acc.tool_results_by_call_id.get(&call_id).cloned();
            }
            if span.input.is_none() {
                span.input = acc.tool_arguments_by_call_id.get(&call_id).cloned();
            }
        }

        let started_at = acc
            .spans
            .iter()
            .map(|s| s.started_at)
            .min()
            .unwrap_or_else(Utc::now);
        let ended_at = acc
            .spans
            .iter()
            .map(|s| s.ended_at)
            .max()
            .unwrap_or(started_at);

        let res = &acc.resource_attrs;
        let department_id = get_str(res, "failuremode.department_id")
            .or_else(|| get_str(res, "service.namespace"))
            .or_else(|| default_department.map(str::to_string))
            .unwrap_or_else(|| "default".to_string());
        let user_id = get_str(res, "failuremode.user_id")
            .or_else(|| get_str(res, "enduser.id"))
            .unwrap_or_else(|| "local-user".to_string());
        let host_id = get_str(res, "failuremode.host_id")
            .or_else(|| get_str(res, "host.name"))
            .unwrap_or_else(|| "unknown-host".to_string());
        let agent_id = get_str(res, "failuremode.agent_id")
            .or_else(|| get_str(res, "gen_ai.agent.name"))
            .or_else(|| get_str(res, "service.name"))
            .unwrap_or_else(|| "unknown-agent".to_string());
        let deployment_mode = get_str(res, "failuremode.deployment_mode")
            .map(|s| parse_deployment_mode(&s))
            .unwrap_or(DeploymentMode::Local);
        let agent_version = get_str(res, "failuremode.agent_version")
            .or_else(|| get_str(res, "service.version"));

        let identity = RunIdentity {
            department_id,
            user_id,
            host_id,
            agent_id,
            deployment_mode,
            agent_version,
            model: acc.model,
        };

        let run_status = acc.explicit_run_status.unwrap_or_else(|| {
            // Check root span (span without parent) status; if root span succeeded, run finished Ok
            // (even if child tool spans had swallowed errors!).
            if let Some(root) = acc.spans.iter().find(|s| s.parent_id.is_none()) {
                match root.status {
                    SpanStatus::Error => RunStatus::Error,
                    SpanStatus::Ok | SpanStatus::Unset => RunStatus::Ok,
                }
            } else {
                RunStatus::Ok
            }
        });

        let best_answer = acc
            .answers
            .into_iter()
            .max_by_key(|c| (c.from_agent_span, c.ended_at))
            .map(|c| c.answer);
        let closing_message_captured = acc.explicit_final_output.is_some() || best_answer.is_some();
        let final_output = acc
            .explicit_final_output
            .or(best_answer)
            .unwrap_or_else(|| {
                acc.spans
                    .iter()
                    .rev()
                    .find_map(|s| s.output.clone())
                    .unwrap_or(Value::Null)
            });

        // When the answer is prose, the size of the run's output is the last list a tool
        // handed back, as it is for Claude Code hook sessions.
        let own_count = acc
            .output_item_count
            .or_else(|| infer_output_item_count(&final_output));
        let last_tool_count = || {
            acc.spans
                .iter()
                .filter(|s| s.kind == SpanKind::Tool)
                .filter_map(|s| {
                    let count = s.output.as_ref().and_then(crate::tool_result_item_count)?;
                    Some((s.ended_at, count))
                })
                .max_by_key(|(ended_at, _)| *ended_at)
                .map(|(_, count)| count)
        };
        let output_item_count = own_count.or_else(last_tool_count);
        let count_is_stand_in = own_count.is_none() && output_item_count.is_some();

        let mut run_attrs = acc.resource_attrs;
        if count_is_stand_in {
            run_attrs.insert(
                crate::OUTPUT_COUNT_SOURCE_ATTR.to_string(),
                Value::String(crate::OUTPUT_COUNT_FROM_LAST_TOOL_RESULT.to_string()),
            );
        }
        run_attrs.insert("otlp.trace_id".to_string(), Value::String(trace_id.clone()));
        run_attrs.insert(
            CLOSING_MESSAGE_ATTR.to_string(),
            Value::String(
                if closing_message_captured {
                    "captured"
                } else {
                    "tool_output_fallback"
                }
                .to_string(),
            ),
        );

        runs.push(UnredactedRun {
            id: trace_id_to_uuid(&trace_id),
            identity,
            started_at,
            ended_at,
            status: run_status,
            spans: acc.spans,
            final_output,
            output_item_count,
            token_count: if acc.has_tokens {
                Some(acc.token_count)
            } else {
                None
            },
            mission_override: acc.mission_override,
            attributes: run_attrs,
        });
    }

    Ok(runs)
}

fn trace_id_to_uuid(trace_id: &str) -> Uuid {
    let trimmed = trace_id.trim();
    if let Ok(uuid) = Uuid::parse_str(trimmed) {
        return uuid;
    }
    Uuid::new_v5(&Uuid::NAMESPACE_OID, trimmed.as_bytes())
}

fn parse_unix_nano(val: Option<&Value>) -> Option<DateTime<Utc>> {
    let nanos: i64 = match val? {
        Value::Number(n) => n
            .as_i64()
            .or_else(|| n.as_u64().and_then(|u| i64::try_from(u).ok()))?,
        Value::String(s) => s.trim().parse::<i64>().ok()?,
        _ => return None,
    };
    let secs = nanos.div_euclid(1_000_000_000);
    let subsec = nanos.rem_euclid(1_000_000_000) as u32;
    Utc.timestamp_opt(secs, subsec).single()
}

fn value_as_u64(v: &Value) -> Option<u64> {
    match v {
        Value::Number(n) => n.as_u64().or_else(|| n.as_i64().and_then(|i| u64::try_from(i).ok())),
        Value::String(s) => s.trim().parse::<u64>().ok(),
        _ => None,
    }
}

fn get_str(map: &Map<String, Value>, key: &str) -> Option<String> {
    map.get(key).and_then(|v| match v {
        Value::String(s) if !s.trim().is_empty() => Some(s.clone()),
        _ => None,
    })
}

fn try_parse_embedded_json(val: &Value) -> Value {
    if let Value::String(s) = val {
        let t = s.trim();
        if (t.starts_with('{') && t.ends_with('}')) || (t.starts_with('[') && t.ends_with(']')) {
            if let Ok(parsed) = serde_json::from_str::<Value>(t) {
                return parsed;
            }
        }
    }
    val.clone()
}

fn extract_span_io(attrs: &Map<String, Value>, keys: &[&str]) -> Option<Value> {
    for key in keys {
        if let Some(v) = attrs.get(*key) {
            return Some(try_parse_embedded_json(v));
        }
    }
    None
}

fn infer_span_kind(name: &str, attrs: &Map<String, Value>) -> SpanKind {
    if let Some(op) = get_str(attrs, "gen_ai.operation.name") {
        let lower = op.to_ascii_lowercase();
        if lower.contains("tool") {
            return SpanKind::Tool;
        }
        if matches!(
            lower.as_str(),
            "chat" | "text_completion" | "generate_content" | "embeddings" | "invoke_agent"
        ) {
            return SpanKind::Llm;
        }
    }
    if attrs.contains_key("gen_ai.tool.name")
        || attrs.contains_key("tool.name")
        || name.starts_with("tool.")
        || name.starts_with("tool:")
        || name.starts_with("mcp.")
    {
        return SpanKind::Tool;
    }
    if attrs.contains_key("http.request.method")
        || attrs.contains_key("http.method")
        || attrs.contains_key("http.url")
        || attrs.contains_key("url.full")
    {
        return SpanKind::Http;
    }
    if attrs.contains_key("gen_ai.system") || attrs.contains_key("gen_ai.request.model") {
        return SpanKind::Llm;
    }
    SpanKind::Internal
}

fn extract_span_status_and_error(
    status: Option<&OtlpStatus>,
    events: &[OtlpEvent],
    attrs: &Map<String, Value>,
    http_status: Option<u16>,
) -> (SpanStatus, Option<SpanError>) {
    let mut span_status = SpanStatus::Unset;
    let mut err_msg: Option<String> = None;
    let mut err_code: Option<String> = get_str(attrs, "error.type")
        .or_else(|| get_str(attrs, "error.code"));

    if let Some(st) = status {
        match st.code.as_ref() {
            Some(Value::Number(n)) if n.as_u64() == Some(2) => {
                span_status = SpanStatus::Error;
            }
            Some(Value::Number(n)) if n.as_u64() == Some(1) => {
                span_status = SpanStatus::Ok;
            }
            Some(Value::String(s)) => {
                let upper = s.to_ascii_uppercase();
                if upper.contains("ERROR") || upper == "2" {
                    span_status = SpanStatus::Error;
                } else if upper.contains("OK") || upper == "1" {
                    span_status = SpanStatus::Ok;
                }
            }
            _ => {}
        }
        if let Some(msg) = &st.message {
            if !msg.trim().is_empty() {
                err_msg = Some(msg.clone());
            }
        }
    }

    for ev in events {
        if ev.name.eq_ignore_ascii_case("exception") || ev.name.eq_ignore_ascii_case("error") {
            span_status = SpanStatus::Error;
            for kv in &ev.attributes {
                if kv.key == "exception.message" || kv.key == "error.message" {
                    if let Some(s) = &kv.value.string_value {
                        if !s.trim().is_empty() {
                            err_msg = Some(s.clone());
                        }
                    }
                }
                if kv.key == "exception.type" || kv.key == "error.type" {
                    if let Some(s) = &kv.value.string_value {
                        if !s.trim().is_empty() {
                            err_code = Some(s.clone());
                        }
                    }
                }
            }
        }
    }

    let is_http_err = http_status.map(|c| c >= 400).unwrap_or(false);
    if is_http_err && span_status == SpanStatus::Unset {
        span_status = SpanStatus::Error;
    }
    // `error.type` is only set on an operation that ended in an error, including a tool
    // call whose result says it failed. Some instrumentations leave the status unset.
    if get_str(attrs, "error.type").is_some() && span_status == SpanStatus::Unset {
        span_status = SpanStatus::Error;
    }

    let error = if span_status == SpanStatus::Error || is_http_err || err_code.is_some() {
        Some(SpanError {
            message: err_msg.unwrap_or_else(|| {
                if let Some(code) = http_status.filter(|&c| c >= 400) {
                    format!("HTTP status {code}")
                } else if let Some(ref c) = err_code {
                    c.clone()
                } else {
                    "span error".to_string()
                }
            }),
            code: err_code,
            http_status,
        })
    } else {
        None
    };

    (span_status, error)
}

fn parse_deployment_mode(s: &str) -> DeploymentMode {
    match s.trim().to_ascii_lowercase().as_str() {
        "cloud" | "server" | "hub" => DeploymentMode::Cloud,
        "hub_synced" | "synced" => DeploymentMode::HubSynced,
        _ => DeploymentMode::Local,
    }
}

fn parse_run_status(s: &str) -> RunStatus {
    match s.trim().to_ascii_lowercase().as_str() {
        "error" | "failed" => RunStatus::Error,
        "cancelled" | "canceled" => RunStatus::Cancelled,
        "timeout" => RunStatus::Timeout,
        _ => RunStatus::Ok,
    }
}

/// The final answer carried by one span, read from the OpenTelemetry GenAI attributes and
/// events. A chat message list is reduced to the text the assistant said, so a list of one
/// message is not mistaken for one result and the wording can be read. A model turn that
/// only asked for tool calls has no answer in it.
fn span_final_answer(
    attrs: &Map<String, Value>,
    events: &[(String, Map<String, Value>)],
) -> Option<Value> {
    let mut raw: Vec<&Value> = Vec::new();
    for key in ["gen_ai.output.messages", "gen_ai.completion"] {
        if let Some(v) = attrs.get(key) {
            raw.push(v);
        }
    }
    for (name, map) in events {
        match name.as_str() {
            "gen_ai.client.inference.operation.details" => {
                if let Some(v) = map.get("gen_ai.output.messages") {
                    raw.push(v);
                }
            }
            // Per-message events from earlier versions of the conventions.
            "gen_ai.choice" => {
                for key in ["message", "gen_ai.completion", "content"] {
                    if let Some(v) = map.get(key) {
                        raw.push(v);
                    }
                }
            }
            "gen_ai.content.completion" => {
                if let Some(v) = map.get("gen_ai.completion") {
                    raw.push(v);
                }
            }
            _ => {}
        }
    }

    for candidate in raw {
        let parsed = try_parse_embedded_json(candidate);
        let looks_like_messages = is_chat_message_list(&parsed)
            || parsed
                .as_object()
                .map(|o| o.contains_key("role") || o.contains_key("content") || o.contains_key("parts"))
                .unwrap_or(false);
        if looks_like_messages {
            let as_message = match &parsed {
                Value::Object(obj) if !obj.contains_key("role") => {
                    let mut with_role = obj.clone();
                    with_role.insert("role".to_string(), Value::String("assistant".to_string()));
                    Value::Object(with_role)
                }
                other => other.clone(),
            };
            if let Some(text) = assistant_message_text(&as_message) {
                return Some(try_parse_embedded_json(&Value::String(text)));
            }
            continue;
        }
        match &parsed {
            Value::Null => {}
            Value::String(s) if s.trim().is_empty() => {}
            _ => return Some(parsed),
        }
    }
    None
}

/// Reads tool calls (`tool_call` parts) and tool results (`tool_call_response` parts) out of
/// a GenAI chat history, keyed by tool call id.
fn collect_tool_parts(
    messages: &Value,
    results: &mut BTreeMap<String, Value>,
    arguments: &mut BTreeMap<String, Value>,
) {
    let Value::Array(items) = messages else {
        return;
    };
    for message in items {
        let Some(Value::Array(parts)) = message.get("parts") else {
            continue;
        };
        for part in parts {
            let Some(obj) = part.as_object() else {
                continue;
            };
            let Some(id) = get_str(obj, "id") else {
                continue;
            };
            match obj.get("type").and_then(Value::as_str) {
                Some("tool_call_response") => {
                    if let Some(response) = obj.get("response").or_else(|| obj.get("result")) {
                        results
                            .entry(id)
                            .or_insert_with(|| try_parse_embedded_json(response));
                    }
                }
                Some("tool_call") => {
                    if let Some(args) = obj.get("arguments") {
                        arguments
                            .entry(id)
                            .or_insert_with(|| try_parse_embedded_json(args));
                    }
                }
                _ => {}
            }
        }
    }
}

fn infer_output_item_count(final_output: &Value) -> Option<u64> {
    if is_chat_message_list(final_output) {
        return None;
    }
    match final_output {
        Value::Array(arr) => Some(arr.len() as u64),
        Value::Object(obj) => {
            for key in ["items", "results", "leads", "records", "rows", "data"] {
                if let Some(Value::Array(arr)) = obj.get(key) {
                    return Some(arr.len() as u64);
                }
            }
            for key in ["count", "total", "returned_count"] {
                if let Some(n) = obj.get(key).and_then(value_as_u64) {
                    return Some(n);
                }
            }
            None
        }
        _ => None,
    }
}
