//! Standard OpenTelemetry GenAI traces, in the shapes the semantic conventions document:
//! `invoke_agent`, `chat` and `execute_tool` spans, `gen_ai.input.messages` and
//! `gen_ai.output.messages` as lists of messages made of parts, tool results in
//! `gen_ai.tool.call.result`, and `error.type` on a tool call that failed.

use fm_core::{
    normalize_otlp_traces, OtlpExportTraceRequest, SpanKind, SpanStatus, UnredactedRun,
    CLOSING_MESSAGE_ATTR,
};
use serde_json::{json, Value};

const TRACE: &str = "5b8efff798038103d269b633813fc60c";

fn string_attr(key: &str, value: &str) -> Value {
    json!({"key": key, "value": {"stringValue": value}})
}

/// A structured attribute as most exporters send it: JSON in a string.
fn json_attr(key: &str, value: &Value) -> Value {
    string_attr(key, &value.to_string())
}

fn span(id: &str, parent: Option<&str>, name: &str, start_s: u64, attributes: Vec<Value>) -> Value {
    let mut span = json!({
        "traceId": TRACE,
        "spanId": id,
        "name": name,
        "kind": 1,
        "startTimeUnixNano": (1_760_000_000_000_000_000u64 + start_s * 1_000_000_000).to_string(),
        "endTimeUnixNano": (1_760_000_000_500_000_000u64 + start_s * 1_000_000_000).to_string(),
        "attributes": attributes,
        "status": {}
    });
    if let Some(parent) = parent {
        span["parentSpanId"] = json!(parent);
    }
    span
}

fn normalize(spans: Vec<Value>) -> UnredactedRun {
    let payload = json!({
        "resourceSpans": [{
            "resource": {"attributes": [
                string_attr("service.name", "support-agent"),
                string_attr("telemetry.sdk.name", "opentelemetry"),
                string_attr("telemetry.sdk.language", "python")
            ]},
            "scopeSpans": [{
                "scope": {"name": "opentelemetry.instrumentation.openai_agents"},
                "spans": spans
            }]
        }]
    });
    let request: OtlpExportTraceRequest = serde_json::from_value(payload).unwrap();
    let mut runs = normalize_otlp_traces(request, None).unwrap();
    assert_eq!(runs.len(), 1);
    runs.remove(0)
}

fn agent_span(output_messages: Option<Value>) -> Value {
    let mut attributes = vec![
        string_attr("gen_ai.operation.name", "invoke_agent"),
        string_attr("gen_ai.agent.name", "support-agent"),
        string_attr("gen_ai.provider.name", "openai"),
    ];
    if let Some(messages) = output_messages {
        attributes.push(json_attr("gen_ai.output.messages", &messages));
    }
    let mut root = span("a000000000000001", None, "invoke_agent support-agent", 0, attributes);
    root["endTimeUnixNano"] = json!("1760000009000000000");
    root
}

fn tool_span(id: &str, start_s: u64, tool: &str, call_id: &str, extra: Vec<Value>) -> Value {
    let mut attributes = vec![
        string_attr("gen_ai.operation.name", "execute_tool"),
        string_attr("gen_ai.tool.name", tool),
        string_attr("gen_ai.tool.type", "function"),
        string_attr("gen_ai.tool.call.id", call_id),
    ];
    attributes.extend(extra);
    span(id, Some("a000000000000001"), &format!("execute_tool {tool}"), start_s, attributes)
}

fn assistant_text(text: &str) -> Value {
    json!([{"role": "assistant", "parts": [{"type": "text", "content": text}], "finish_reason": "stop"}])
}

#[test]
fn the_final_answer_is_the_assistant_text_not_a_list_of_one_message() {
    let run = normalize(vec![
        agent_span(Some(assistant_text(
            "I could not reach the orders service, so the refund total is missing.",
        ))),
        tool_span(
            "b000000000000001",
            1,
            "get_orders",
            "call_1",
            vec![
                json_attr("gen_ai.tool.call.arguments", &json!({"customer": "c_19"})),
                json_attr("gen_ai.tool.call.result", &json!({"orders": [{"id": 1}, {"id": 2}, {"id": 3}]})),
            ],
        ),
    ]);

    assert_eq!(
        run.final_output,
        json!("I could not reach the orders service, so the refund total is missing.")
    );
    assert_eq!(run.attributes[CLOSING_MESSAGE_ATTR], json!("captured"));
    // The message list is one answer. The size of the output is the list the tool returned.
    assert_eq!(run.output_item_count, Some(3));

    let tool = run.spans.iter().find(|s| s.id == "b000000000000001").unwrap();
    assert_eq!(tool.kind, SpanKind::Tool);
    assert_eq!(tool.input, Some(json!({"customer": "c_19"})));
    assert_eq!(tool.output.as_ref().unwrap()["orders"].as_array().unwrap().len(), 3);
}

#[test]
fn the_answer_comes_from_the_agent_span_or_the_last_model_call() {
    // No content on the agent span: the last chat span's answer is the closing message,
    // and a turn that only asked for a tool is not an answer.
    let asks_for_tool = json!([{"role": "assistant", "parts": [
        {"type": "tool_call", "id": "call_1", "name": "get_weather", "arguments": {"location": "Paris"}}
    ], "finish_reason": "tool_call"}]);
    let chat = |id: &str, start: u64, output: &Value| {
        span(
            id,
            Some("a000000000000001"),
            "chat gpt-4.1",
            start,
            vec![
                string_attr("gen_ai.operation.name", "chat"),
                string_attr("gen_ai.request.model", "gpt-4.1"),
                json_attr("gen_ai.output.messages", output),
            ],
        )
    };
    let run = normalize(vec![
        agent_span(None),
        chat("c000000000000001", 1, &asks_for_tool),
        tool_span("b000000000000001", 2, "get_weather", "call_1", vec![]),
        chat(
            "c000000000000002",
            3,
            &assistant_text("The weather in Paris is currently rainy with a temperature of 57°F."),
        ),
    ]);
    assert_eq!(
        run.final_output,
        json!("The weather in Paris is currently rainy with a temperature of 57°F.")
    );

    // The agent span's own answer wins over an earlier model call inside it.
    let run = normalize(vec![
        agent_span(Some(assistant_text("Paris: rain, 57°F. Pack an umbrella."))),
        chat("c000000000000002", 3, &assistant_text("Draft answer.")),
    ]);
    assert_eq!(run.final_output, json!("Paris: rain, 57°F. Pack an umbrella."));
}

#[test]
fn tool_results_recorded_only_in_the_message_history_reach_their_tool_span() {
    // The tool span carries no content (the default). The next model call's input
    // messages hold the call and its response, matched by call id.
    let history = json!([
        {"role": "user", "parts": [{"type": "text", "content": "Weather in Paris?"}]},
        {"role": "assistant", "parts": [
            {"type": "tool_call", "id": "call_VSPygqKTWdrhaFErNvMV18Yl", "name": "get_weather", "arguments": {"location": "Paris"}}
        ]},
        {"role": "tool", "parts": [
            {"type": "tool_call_response", "id": "call_VSPygqKTWdrhaFErNvMV18Yl", "response": "rainy, 57°F"}
        ]}
    ]);
    let run = normalize(vec![
        agent_span(None),
        tool_span("b000000000000001", 1, "get_weather", "call_VSPygqKTWdrhaFErNvMV18Yl", vec![]),
        span(
            "c000000000000002",
            Some("a000000000000001"),
            "chat gpt-4.1",
            2,
            vec![
                string_attr("gen_ai.operation.name", "chat"),
                json_attr("gen_ai.input.messages", &history),
                json_attr("gen_ai.output.messages", &assistant_text("Rainy, 57°F.")),
            ],
        ),
    ]);
    let tool = run.spans.iter().find(|s| s.id == "b000000000000001").unwrap();
    assert_eq!(tool.output, Some(json!("rainy, 57°F")));
    assert_eq!(tool.input, Some(json!({"location": "Paris"})));
    assert_eq!(run.final_output, json!("Rainy, 57°F."));
}

#[test]
fn the_details_event_carries_the_answer_when_attributes_do_not() {
    let mut root = agent_span(None);
    root["events"] = json!([{
        "name": "gen_ai.client.inference.operation.details",
        "timeUnixNano": "1760000008000000000",
        "attributes": [json_attr(
            "gen_ai.output.messages",
            &assistant_text("Refund issued for order 1182.")
        )]
    }]);
    let run = normalize(vec![root]);
    assert_eq!(run.final_output, json!("Refund issued for order 1182."));
    assert_eq!(run.attributes[CLOSING_MESSAGE_ATTR], json!("captured"));
}

#[test]
fn a_failed_tool_call_is_an_error_span_whether_or_not_the_status_says_so() {
    // `error.type` is set when the call failed or its result says it failed. Some
    // instrumentations leave the span status unset.
    let run = normalize(vec![
        agent_span(Some(assistant_text("All done. Your subscription is updated."))),
        tool_span(
            "b000000000000001",
            1,
            "update_subscription",
            "call_1",
            vec![string_attr("error.type", "timeout")],
        ),
    ]);
    let tool = run.spans.iter().find(|s| s.id == "b000000000000001").unwrap();
    assert_eq!(tool.status, SpanStatus::Error);
    assert_eq!(tool.error.as_ref().unwrap().code.as_deref(), Some("timeout"));
    // The agent span finished without an error, so the run still reads as a success.
    assert_eq!(run.status, fm_core::RunStatus::Ok);
}

#[test]
fn a_trace_with_no_recorded_content_says_the_closing_message_is_missing() {
    // Recording content is opt-in. By default a trace has neither messages nor results.
    let run = normalize(vec![
        agent_span(None),
        tool_span("b000000000000001", 1, "get_orders", "call_1", vec![]),
    ]);
    assert_eq!(run.final_output, Value::Null);
    assert_eq!(
        run.attributes[CLOSING_MESSAGE_ATTR],
        json!("tool_output_fallback")
    );
    assert_eq!(run.output_item_count, None);
}
