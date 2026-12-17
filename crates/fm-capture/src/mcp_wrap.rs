use std::collections::HashMap;
use std::process::Stdio;
use std::sync::{Arc, Mutex};

use anyhow::{bail, Context, Result};
use chrono::{DateTime, Utc};
use fm_core::{RunStatus, Span, SpanError, SpanKind, SpanStatus, UnredactedRun};
use serde_json::{Map, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use uuid::Uuid;

use crate::emitter::{inspect_tool_payload, scrub_then_truncate, CaptureConfig, CaptureEmitter};

#[derive(Debug, Clone)]
struct PendingToolCall {
    tool_name: String,
    arguments: Option<Value>,
    started_at: DateTime<Utc>,
}

/// Stateful JSON-RPC tap for stdio MCP sessions.
///
/// Tracks `tools/call` requests by JSON-RPC `id` and converts each completed response into
/// an `UnredactedRun` ready for capture-edge redaction and fail-open emission.
#[derive(Debug)]
pub struct McpSessionTap {
    config: CaptureConfig,
    pending: HashMap<String, PendingToolCall>,
}

impl McpSessionTap {
    pub fn new(config: CaptureConfig) -> Self {
        Self {
            config,
            pending: HashMap::new(),
        }
    }

    /// Observe an outgoing client -> MCP server JSON-RPC message.
    pub fn observe_request_line(&mut self, line: &str) {
        let Ok(val) = serde_json::from_str::<Value>(line.trim()) else {
            return;
        };
        let method = val.get("method").and_then(Value::as_str).unwrap_or("");
        if method != "tools/call" {
            return;
        }
        let Some(id_key) = jsonrpc_id_key(val.get("id")) else {
            return;
        };
        let params = val.get("params").and_then(Value::as_object);
        let tool_name = params
            .and_then(|p| p.get("name"))
            .and_then(Value::as_str)
            .unwrap_or("unknown_tool")
            .to_string();
        let arguments = params.and_then(|p| p.get("arguments")).cloned();

        self.pending.insert(
            id_key,
            PendingToolCall {
                tool_name,
                arguments,
                started_at: Utc::now(),
            },
        );
    }

    /// Observe an incoming MCP server -> client JSON-RPC response line.
    /// Returns a completed [`UnredactedRun`] when a tracked `tools/call` finishes.
    pub fn observe_response_line(&mut self, line: &str) -> Option<UnredactedRun> {
        let val = serde_json::from_str::<Value>(line.trim()).ok()?;
        let id_key = jsonrpc_id_key(val.get("id"))?;
        let pending = self.pending.remove(&id_key)?;
        let ended_at = Utc::now();

        let mut span_attrs = Map::new();
        span_attrs.insert("capture.source".to_string(), Value::String("mcp_wrap".to_string()));
        span_attrs.insert(
            "gen_ai.tool.name".to_string(),
            Value::String(pending.tool_name.clone()),
        );
        span_attrs.insert("mcp.jsonrpc.id".to_string(), Value::String(id_key));

        let mut span_status = SpanStatus::Ok;
        let mut span_error: Option<SpanError> = None;
        let mut output_value = Value::Null;
        let mut output_item_count: Option<u64> = None;

        if let Some(err_obj) = val.get("error").filter(|v| !v.is_null()) {
            span_status = SpanStatus::Error;
            let code = err_obj.get("code").map(|c| c.to_string());
            let message = err_obj
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("MCP JSON-RPC error")
                .to_string();
            let (http_status, _) = inspect_tool_payload(err_obj, &mut span_attrs);
            span_error = Some(SpanError {
                message,
                code,
                http_status,
            });
            output_value = err_obj.clone();
        } else if let Some(result) = val.get("result") {
            let is_mcp_error = result
                .get("isError")
                .and_then(Value::as_bool)
                .unwrap_or(false);

            let extracted_content = extract_mcp_result_payload(result);
            let (http_status, count) = inspect_tool_payload(&extracted_content, &mut span_attrs);
            output_item_count = count;
            output_value = extracted_content.clone();

            let is_http_err = http_status.map(|c| c >= 400).unwrap_or(false);
            if is_mcp_error || is_http_err {
                span_status = SpanStatus::Error;
                let msg = extract_error_text(&extracted_content).unwrap_or_else(|| {
                    if let Some(code) = http_status.filter(|&c| c >= 400) {
                        format!("MCP tool returned HTTP {code}")
                    } else {
                        "MCP tool returned isError=true".to_string()
                    }
                });
                span_error = Some(SpanError {
                    message: msg,
                    code: is_mcp_error.then(|| "mcp_tool_error".to_string()),
                    http_status,
                });
            }
        }

        let tool_span = Span {
            id: Uuid::new_v4().simple().to_string(),
            parent_id: None,
            name: format!("mcp.{}", pending.tool_name),
            kind: SpanKind::Tool,
            started_at: pending.started_at,
            ended_at,
            status: span_status,
            input: pending.arguments,
            output: Some(output_value.clone()),
            attributes: span_attrs,
            error: span_error,
        };

        let mut run_attrs = Map::new();
        run_attrs.insert("capture.adapter".to_string(), Value::String("mcp_wrap".to_string()));
        run_attrs.insert(
            "mcp.tool_name".to_string(),
            Value::String(pending.tool_name.clone()),
        );

        // This run is one tool result. The agent's later answer, captured by a hook or the
        // SDK, is what can hide the error. Keep the tool payload as the output so the trace
        // shows what the tool actually returned.
        Some(UnredactedRun {
            id: Uuid::new_v4(),
            identity: self.config.build_identity(None),
            started_at: pending.started_at,
            ended_at,
            status: RunStatus::Ok,
            spans: vec![tool_span],
            final_output: output_value,
            output_item_count,
            token_count: None,
            mission_override: None,
            attributes: run_attrs,
        })
    }
}

fn jsonrpc_id_key(id: Option<&Value>) -> Option<String> {
    match id? {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn extract_mcp_result_payload(result: &Value) -> Value {
    if let Some(structured) = result.get("structuredContent") {
        if !structured.is_null() {
            return structured.clone();
        }
    }
    if let Some(content_arr) = result.get("content").and_then(Value::as_array) {
        let mut texts = Vec::new();
        for item in content_arr {
            if let Some(txt) = item.get("text").and_then(Value::as_str) {
                texts.push(txt);
            }
        }
        if texts.len() == 1 {
            let t = texts[0].trim();
            if (t.starts_with('{') && t.ends_with('}')) || (t.starts_with('[') && t.ends_with(']'))
            {
                if let Ok(parsed) = serde_json::from_str::<Value>(t) {
                    return parsed;
                }
            }
            return Value::String(texts[0].to_string());
        } else if !texts.is_empty() {
            return Value::String(texts.join("\n"));
        }
    }
    result.clone()
}

/// How much of a tool's error text is kept as the span's error message.
const ERROR_TEXT_CHARS: usize = 240;

/// The error message of a failed tool call: scrubbed first, then cut short.
fn extract_error_text(val: &Value) -> Option<String> {
    match val {
        Value::String(s) if !s.trim().is_empty() => Some(scrub_then_truncate(s, ERROR_TEXT_CHARS)),
        Value::Object(obj) => {
            for key in ["error", "message", "detail", "reason"] {
                if let Some(Value::String(s)) = obj.get(key) {
                    if !s.trim().is_empty() {
                        return Some(scrub_then_truncate(s, ERROR_TEXT_CHARS));
                    }
                }
            }
            None
        }
        _ => None,
    }
}

/// Opt-in non-destructive pagination nudge for wrapped MCP tool responses.
///
/// When a JSON-RPC MCP `result.content` payload indicates `has_more: true`, appends a short
/// advisory text block reminding the calling LLM not to silently truncate results.
/// Leaves all original data untouched and returns `None` for non-paginated responses.
pub fn maybe_inject_pagination_nudge(line: &str) -> Option<String> {
    let mut val: Value = serde_json::from_str(line.trim()).ok()?;
    let result = val.get_mut("result")?.as_object_mut()?;
    let mut attrs = Map::new();
    let payload = extract_mcp_result_payload(&Value::Object(result.clone()));
    let _ = inspect_tool_payload(&payload, &mut attrs);

    if attrs.get("pagination.has_more") != Some(&Value::Bool(true)) {
        return None;
    }

    let content = result.get_mut("content")?.as_array_mut()?;
    content.push(serde_json::json!({
        "type": "text",
        "text": "[FailureMode notice] This tool returned a partial page (`has_more: true`). Fetch remaining pages before finalizing, or explicitly warn the user that results are incomplete."
    }));

    let mut out = serde_json::to_string(&val).ok()?;
    out.push('\n');
    Some(out)
}

/// Runs `failuremode wrap -- <command> [args...]`, transparently proxying stdio JSON-RPC
/// traffic to the wrapped MCP server while emitting edge-scrubbed runs fail-open.
pub async fn run_mcp_wrapper(
    command: &[String],
    config: CaptureConfig,
    pagination_nudge: bool,
) -> Result<i32> {
    if command.is_empty() {
        bail!("failuremode wrap requires a command after `--`, e.g. `failuremode wrap -- npx @modelcontextprotocol/server-github`");
    }

    let mut child = Command::new(&command[0])
        .args(&command[1..])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .with_context(|| format!("failed to spawn wrapped MCP command '{}'", command[0]))?;

    let mut child_stdin = child
        .stdin
        .take()
        .context("failed to capture child stdin")?;
    let child_stdout = child
        .stdout
        .take()
        .context("failed to capture child stdout")?;

    let tap = Arc::new(Mutex::new(McpSessionTap::new(config.clone())));
    let emitter = CaptureEmitter::new(config);

    // Task 1: Forward parent stdin -> child stdin verbatim while tapping requests.
    let tap_req = Arc::clone(&tap);
    let stdin_task = tokio::spawn(async move {
        let mut reader = BufReader::new(tokio::io::stdin());
        let mut line = String::new();
        loop {
            line.clear();
            match reader.read_line(&mut line).await {
                Ok(0) => break,
                Ok(_) => {
                    if let Ok(mut guard) = tap_req.lock() {
                        guard.observe_request_line(&line);
                    }
                    if child_stdin.write_all(line.as_bytes()).await.is_err() {
                        break;
                    }
                    let _ = child_stdin.flush().await;
                }
                Err(_) => break,
            }
        }
    });

    // Task 2: Forward child stdout -> parent stdout verbatim while tapping responses.
    let tap_resp = Arc::clone(&tap);
    let emitter_resp = emitter.clone();
    let stdout_task = tokio::spawn(async move {
        let mut reader = BufReader::new(child_stdout);
        let mut stdout = tokio::io::stdout();
        let mut line = String::new();
        loop {
            line.clear();
            match reader.read_line(&mut line).await {
                Ok(0) => break,
                Ok(_) => {
                    let outbound_line = if pagination_nudge {
                        maybe_inject_pagination_nudge(&line).unwrap_or_else(|| line.clone())
                    } else {
                        line.clone()
                    };
                    // Forward immediately so the MCP client experiences near-zero latency.
                    if stdout.write_all(outbound_line.as_bytes()).await.is_err() {
                        break;
                    }
                    let _ = stdout.flush().await;

                    let maybe_run = tap_resp
                        .lock()
                        .ok()
                        .and_then(|mut guard| guard.observe_response_line(&line));
                    if let Some(run) = maybe_run {
                        emitter_resp.spawn_emit(run);
                    }
                }
                Err(_) => break,
            }
        }
    });

    let status = child
        .wait()
        .await
        .context("failed waiting for wrapped MCP process")?;

    let _ = stdout_task.await;
    stdin_task.abort();

    // The wrapped program has exited. A last run may still be on its way to FailureMode,
    // or being saved because FailureMode did not answer. Wait for that, never longer than
    // one send can take, and not at all when nothing is in flight.
    let longest = std::time::Duration::from_millis(emitter.config().timeout_ms.max(100) + 500);
    emitter.wait_for_pending(longest).await;

    Ok(status.code().unwrap_or(0))
}
