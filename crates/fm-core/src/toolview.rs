//! One place that opens a tool result, whatever wrapper it arrived in.
//!
//! A tool result reaches FailureMode as a plain JSON value, as JSON inside a string, or inside
//! the MCP content envelope (`[{"type":"text","text":"…"}]` or
//! `{"content":[…],"isError":true}`). Every check that reads a result (errors, pagination,
//! empty results, item counts) goes through [`open_tool_result`] so they all see the same
//! thing. What is stored is left as it arrived.

use std::borrow::Cow;

use serde_json::Value;

/// A tool result with its wrapper taken off.
#[derive(Debug, Clone, Default)]
pub struct ToolResultView<'a> {
    /// Structured values: the result itself, JSON parsed out of a string, or JSON parsed out
    /// of the text blocks of an MCP envelope.
    pub structured: Vec<Cow<'a, Value>>,
    /// Text that is not JSON: a plain string result, or prose text blocks.
    pub texts: Vec<Cow<'a, str>>,
    /// The envelope said the call failed (`isError` / `is_error`).
    pub flagged_error: bool,
    /// The result arrived in an MCP content envelope.
    pub envelope: bool,
    /// Text that starts as JSON and stops before it is finished.
    pub cut_off_json: bool,
}

impl ToolResultView<'_> {
    /// Nothing to read: null, an empty string, or an envelope with no text in it.
    pub fn is_empty(&self) -> bool {
        self.structured.is_empty() && self.texts.is_empty() && !self.cut_off_json
    }

    /// The first structured value that is a JSON object.
    pub fn first_object(&self) -> Option<&serde_json::Map<String, Value>> {
        self.structured.iter().find_map(|v| v.as_object())
    }

    /// How many items the result carries, counted on its dominant array.
    pub fn item_count(&self) -> Option<u64> {
        self.structured
            .iter()
            .find_map(|v| dominant_array(v))
            .map(|arr| arr.len() as u64)
    }
}

const CONTENT_BLOCK_TYPES: &[&str] = &[
    "text",
    "image",
    "audio",
    "resource",
    "resource_link",
    "tool_result",
];

fn is_content_block(value: &Value) -> bool {
    value
        .as_object()
        .and_then(|obj| obj.get("type"))
        .and_then(Value::as_str)
        .map(|kind| CONTENT_BLOCK_TYPES.contains(&kind))
        .unwrap_or(false)
}

fn is_content_block_list(value: &Value) -> bool {
    match value {
        Value::Array(items) => !items.is_empty() && items.iter().all(is_content_block),
        _ => false,
    }
}

/// The content blocks of an MCP `CallToolResult`, when `value` is one.
fn envelope_parts(value: &Value) -> Option<(&[Value], bool, Option<&Value>)> {
    match value {
        Value::Array(items) if is_content_block_list(value) => Some((items.as_slice(), false, None)),
        Value::Object(obj) => {
            let content = obj.get("content")?.as_array()?;
            let flagged = ["isError", "is_error"]
                .iter()
                .any(|key| obj.get(*key) == Some(&Value::Bool(true)));
            let has_flag_key = obj.contains_key("isError") || obj.contains_key("is_error");
            let structured = obj
                .get("structuredContent")
                .or_else(|| obj.get("structured_content"))
                .filter(|v| !v.is_null());
            let looks_like_blocks = content.iter().all(is_content_block);
            if !looks_like_blocks || (content.is_empty() && !has_flag_key && structured.is_none())
            {
                return None;
            }
            Some((content.as_slice(), flagged, structured))
        }
        _ => None,
    }
}

/// What one piece of text turned out to be.
enum TextKind {
    Json(Value),
    CutOffJson,
    Prose,
    Blank,
}

fn classify_text(text: &str) -> TextKind {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return TextKind::Blank;
    }
    let first = trimmed.as_bytes()[0];
    if first != b'{' && first != b'[' {
        return TextKind::Prose;
    }
    match serde_json::from_str::<Value>(trimmed) {
        Ok(value) => TextKind::Json(value),
        Err(err) => {
            // One JSON document per line is a complete result, not a broken one.
            let lines: Vec<&str> = trimmed
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .collect();
            if lines.len() > 1 {
                let parsed: Vec<Value> = lines
                    .iter()
                    .filter_map(|l| serde_json::from_str::<Value>(l).ok())
                    .collect();
                if parsed.len() == lines.len() {
                    return TextKind::Json(Value::Array(parsed));
                }
            }
            if err.is_eof() && starts_like_json(trimmed) {
                TextKind::CutOffJson
            } else {
                TextKind::Prose
            }
        }
    }
}

/// `{"…` or `[{…` and friends: the opening of a JSON document, not prose in brackets.
fn starts_like_json(trimmed: &str) -> bool {
    let mut chars = trimmed.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    let next = chars.find(|c| !c.is_whitespace());
    match (first, next) {
        ('{', Some('"')) => true,
        ('[', Some(c)) => matches!(c, '{' | '[' | '"') || c.is_ascii_digit(),
        _ => false,
    }
}

/// How many envelopes inside one another are opened. A gateway that forwards another
/// server's result as text adds one layer.
const MAX_ENVELOPE_DEPTH: usize = 3;

/// Adds JSON that was parsed out of text. When it is itself an envelope, which happens when
/// one tool server forwards another's result as text, it is opened too.
fn absorb_parsed(view: &mut ToolResultView<'_>, value: Value, depth: usize) {
    if depth < MAX_ENVELOPE_DEPTH {
        if let Some((blocks, flagged, structured)) = envelope_parts(&value) {
            view.envelope = true;
            view.flagged_error |= flagged;
            if let Some(structured) = structured {
                view.structured.push(Cow::Owned(structured.clone()));
            }
            for block in blocks {
                let text = block
                    .as_object()
                    .filter(|obj| obj.get("type").and_then(Value::as_str) == Some("text"))
                    .and_then(|obj| obj.get("text"))
                    .and_then(Value::as_str);
                let Some(text) = text else { continue };
                match classify_text(text) {
                    TextKind::Json(inner) => absorb_parsed(view, inner, depth + 1),
                    TextKind::CutOffJson => view.cut_off_json = true,
                    TextKind::Prose => view.texts.push(Cow::Owned(text.to_string())),
                    TextKind::Blank => {}
                }
            }
            return;
        }
    }
    view.structured.push(Cow::Owned(value));
}

/// Opens a tool result: takes off the MCP envelope, parses JSON held in text, and keeps
/// prose as text. Image and other non-text blocks are ignored.
pub fn open_tool_result(output: &Value) -> ToolResultView<'_> {
    let mut view = ToolResultView::default();

    // A note left in place of a result that was too large to keep is not the result. There
    // is nothing here to read.
    if crate::is_too_large_note(output) {
        return view;
    }

    if let Some((blocks, flagged, structured)) = envelope_parts(output) {
        view.envelope = true;
        view.flagged_error = flagged;
        if let Some(structured) = structured {
            view.structured.push(Cow::Borrowed(structured));
        }
        for block in blocks {
            let Some(obj) = block.as_object() else {
                continue;
            };
            if obj.get("type").and_then(Value::as_str) != Some("text") {
                continue;
            }
            let Some(text) = obj.get("text").and_then(Value::as_str) else {
                continue;
            };
            match classify_text(text) {
                TextKind::Json(value) => absorb_parsed(&mut view, value, 1),
                TextKind::CutOffJson => view.cut_off_json = true,
                TextKind::Prose => view.texts.push(Cow::Borrowed(text)),
                TextKind::Blank => {}
            }
        }
        return view;
    }

    match output {
        Value::Null => {}
        Value::String(text) => match classify_text(text) {
            TextKind::Json(value) => absorb_parsed(&mut view, value, 0),
            TextKind::CutOffJson => view.cut_off_json = true,
            TextKind::Prose => view.texts.push(Cow::Borrowed(text.as_str())),
            TextKind::Blank => {}
        },
        other => view.structured.push(Cow::Borrowed(other)),
    }

    view
}

/// Keys that usually name the list of results.
const PREFERRED_LIST_KEYS: &[&str] = &[
    "items", "results", "records", "rows", "data", "leads", "entries", "hits", "values",
    "nodes", "edges", "list", "objects", "documents", "docs", "matches", "elements",
    "contents", "resources", "members", "issues", "messages",
];

/// Keys whose arrays describe the result rather than being the result.
const NON_RESULT_LIST_KEYS: &[&str] = &[
    "errors",
    "warnings",
    "notes",
    "caveats",
    "links",
    "_links",
    "headers",
    "columns",
    "fields",
    "schema",
    "facets",
    "aggregations",
    "scopes",
    "permissions",
    "status_codes",
    "sort",
    "order",
    "filters",
    "parts",
];

/// Wrapper keys worth looking inside when the top level holds no list.
const WRAPPER_KEYS: &[&str] = &[
    "data", "result", "results", "response", "body", "payload", "output", "page", "value",
];

/// The array that holds the results in a tool output, whatever its key is called.
///
/// A top-level array is the result. In an object, a well-known list key wins, then the
/// longest array of objects, then the longest array of anything. When the top level has no
/// array the search goes into wrapper objects (`data`, `result`, `body`, a GraphQL
/// connection) a few levels down.
pub fn dominant_array(value: &Value) -> Option<&Vec<Value>> {
    dominant_array_at(value, 0)
}

fn dominant_array_at(value: &Value, depth: usize) -> Option<&Vec<Value>> {
    match value {
        Value::Array(items) => Some(items),
        Value::Object(map) => {
            for key in PREFERRED_LIST_KEYS {
                if let Some(Value::Array(items)) = map.get(*key) {
                    return Some(items);
                }
            }

            let mut best: Option<&Vec<Value>> = None;
            let mut best_rank = (0u8, 0usize);
            for (key, val) in map {
                let Value::Array(items) = val else {
                    continue;
                };
                if NON_RESULT_LIST_KEYS.contains(&key.to_ascii_lowercase().as_str()) {
                    continue;
                }
                let of_objects = items.first().map(Value::is_object).unwrap_or(true);
                let rank = (u8::from(of_objects), items.len());
                if best.is_none() || rank > best_rank {
                    best = Some(items);
                    best_rank = rank;
                }
            }
            if best.is_some() {
                return best;
            }

            if depth >= 3 {
                return None;
            }
            for key in WRAPPER_KEYS {
                if let Some(inner @ Value::Object(_)) = map.get(*key) {
                    if let Some(found) = dominant_array_at(inner, depth + 1) {
                        return Some(found);
                    }
                }
            }
            // A single nested object (`{"products": {"edges": […]}}`) is a wrapper too.
            let mut nested = map.values().filter(|v| v.is_object());
            if let (Some(only), None) = (nested.next(), nested.next()) {
                return dominant_array_at(only, depth + 1);
            }
            None
        }
        _ => None,
    }
}

/// How many items a raw tool output carries: opens the envelope, then counts the dominant array.
pub fn tool_result_item_count(output: &Value) -> Option<u64> {
    open_tool_result(output).item_count()
}

fn is_chat_message(value: &Value) -> bool {
    value
        .as_object()
        .map(|obj| {
            obj.get("role").map(Value::is_string).unwrap_or(false)
                && (obj.contains_key("parts") || obj.contains_key("content"))
        })
        .unwrap_or(false)
}

/// True when `value` is a list of chat messages (`[{"role":"assistant","parts":[…]}]`), the
/// shape the OpenTelemetry GenAI conventions use for `gen_ai.output.messages`.
pub fn is_chat_message_list(value: &Value) -> bool {
    match value {
        Value::Array(items) => !items.is_empty() && items.iter().all(is_chat_message),
        _ => false,
    }
}

fn message_text(message: &Value) -> Option<String> {
    let obj = message.as_object()?;
    let mut pieces: Vec<&str> = Vec::new();
    if let Some(Value::Array(parts)) = obj.get("parts") {
        for part in parts {
            let Some(part_obj) = part.as_object() else {
                continue;
            };
            if part_obj.get("type").and_then(Value::as_str) != Some("text") {
                continue;
            }
            if let Some(text) = part_obj
                .get("content")
                .or_else(|| part_obj.get("text"))
                .and_then(Value::as_str)
            {
                pieces.push(text);
            }
        }
    }
    match obj.get("content") {
        Some(Value::String(text)) => pieces.push(text),
        Some(Value::Array(blocks)) => {
            for block in blocks {
                match block {
                    Value::String(text) => pieces.push(text),
                    Value::Object(block_obj)
                        if block_obj.get("type").and_then(Value::as_str) == Some("text") =>
                    {
                        if let Some(text) = block_obj
                            .get("text")
                            .or_else(|| block_obj.get("content"))
                            .and_then(Value::as_str)
                        {
                            pieces.push(text);
                        }
                    }
                    _ => {}
                }
            }
        }
        _ => {}
    }
    let joined = pieces
        .iter()
        .map(|p| p.trim())
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    (!joined.is_empty()).then_some(joined)
}

/// The text the assistant said in a chat message or a list of them. Tool calls, tool
/// results, and user or system messages are left out. The last assistant text wins.
pub fn assistant_message_text(value: &Value) -> Option<String> {
    let messages: Vec<&Value> = match value {
        Value::Array(items) if is_chat_message_list(value) => items.iter().collect(),
        single if is_chat_message(single) => vec![single],
        _ => return None,
    };
    messages
        .iter()
        .rev()
        .filter(|m| {
            let role = m
                .get("role")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_ascii_lowercase();
            matches!(role.as_str(), "assistant" | "model" | "ai")
        })
        .find_map(|m| message_text(m))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_text_block_holding_json_is_read_as_json() {
        let out = json!([{"type": "text", "text": "{\"items\": [1, 2, 3], \"has_more\": true}"}]);
        let view = open_tool_result(&out);
        assert!(view.envelope);
        assert!(!view.flagged_error);
        assert_eq!(view.item_count(), Some(3));
        assert_eq!(
            view.first_object().and_then(|o| o.get("has_more")),
            Some(&json!(true))
        );
    }

    #[test]
    fn an_envelope_forwarded_inside_another_is_opened_too() {
        let inner = json!([{"type": "text", "text": "{\"rows\": [{\"id\": 1}, {\"id\": 2}], \"has_more\": true}"}]);
        let outer = json!([{"type": "text", "text": inner.to_string()}]);
        let view = open_tool_result(&outer);
        assert!(view.envelope);
        assert_eq!(view.item_count(), Some(2));
        assert_eq!(view.first_object().unwrap()["has_more"], json!(true));

        let failed = json!({"content": [{"type": "text", "text": "upstream timed out"}], "isError": true});
        let outer = json!({"content": [{"type": "text", "text": failed.to_string()}], "isError": false});
        let view = open_tool_result(&outer);
        assert!(view.flagged_error);
        assert_eq!(view.texts, vec!["upstream timed out"]);

        // A row that happens to be a list of text blocks, far down, is left as data.
        let mut deep = json!([{"type": "text", "text": "{\"ok\": true}"}]);
        for _ in 0..5 {
            deep = json!([{"type": "text", "text": deep.to_string()}]);
        }
        let view = open_tool_result(&deep);
        assert!(view.first_object().is_none());
    }

    #[test]
    fn the_error_flag_and_prose_come_through_and_images_are_ignored() {
        let out = json!({
            "content": [
                {"type": "image", "data": "aGk=", "mimeType": "image/png"},
                {"type": "text", "text": "Error: 429 Too Many Requests"}
            ],
            "isError": true
        });
        let view = open_tool_result(&out);
        assert!(view.envelope && view.flagged_error);
        assert_eq!(view.texts.len(), 1);
        assert!(view.structured.is_empty());
    }

    #[test]
    fn an_object_that_merely_has_a_content_field_is_not_an_envelope() {
        let out = json!({"content": "release notes", "id": 7});
        let view = open_tool_result(&out);
        assert!(!view.envelope);
        assert_eq!(view.structured.len(), 1);

        let page = json!({"content": [{"id": 1}, {"id": 2}], "last": false});
        assert!(!open_tool_result(&page).envelope);
        assert_eq!(tool_result_item_count(&page), Some(2));
    }

    #[test]
    fn json_in_a_string_is_parsed_and_cut_off_json_is_noticed() {
        let whole = json!("{\"results\": [{\"id\": 1}]}");
        assert_eq!(tool_result_item_count(&whole), Some(1));

        let cut = json!("{\"results\": [{\"id\": 1, \"name\": \"Acme\"}, {\"id\": 2, \"name\": \"Nor");
        let view = open_tool_result(&cut);
        assert!(view.cut_off_json);
        assert!(view.structured.is_empty());
    }

    #[test]
    fn prose_in_brackets_and_json_lines_are_not_cut_off_json() {
        assert!(!open_tool_result(&json!("[INFO] started the export")).cut_off_json);
        assert!(!open_tool_result(&json!("{placeholder} was not replaced")).cut_off_json);
        let lines = json!("{\"id\": 1}\n{\"id\": 2}\n");
        let view = open_tool_result(&lines);
        assert!(!view.cut_off_json);
        assert_eq!(view.item_count(), Some(2));
    }

    #[test]
    fn the_dominant_array_is_found_under_any_key() {
        assert_eq!(tool_result_item_count(&json!({"flagged": [], "took_ms": 3})), Some(0));
        assert_eq!(
            tool_result_item_count(&json!({"Contents": [{"Key": "a"}, {"Key": "b"}], "IsTruncated": true})),
            Some(2)
        );
        assert_eq!(
            tool_result_item_count(
                &json!({"data": {"products": {"edges": [{"node": {}}, {"node": {}}], "pageInfo": {"hasNextPage": true}}}})
            ),
            Some(2)
        );
        assert_eq!(
            tool_result_item_count(&json!({"columns": ["a", "b"], "tickets": [{"a": 1}]})),
            Some(1)
        );
        assert_eq!(
            tool_result_item_count(&json!({"error": null, "errors": [], "failed": 0, "ok": true})),
            None
        );
        assert_eq!(tool_result_item_count(&json!({"count": 4812, "region": "us"})), None);
    }

    #[test]
    fn assistant_text_is_read_from_genai_and_chat_message_lists() {
        let genai = json!([
            {"role": "assistant", "parts": [{"type": "text", "content": "Done. The CRM timed out."}], "finish_reason": "stop"}
        ]);
        assert!(is_chat_message_list(&genai));
        assert_eq!(
            assistant_message_text(&genai).as_deref(),
            Some("Done. The CRM timed out.")
        );

        let chat = json!([
            {"role": "user", "content": "hi"},
            {"role": "assistant", "content": [{"type": "text", "text": "All set."}]}
        ]);
        assert_eq!(assistant_message_text(&chat).as_deref(), Some("All set."));

        let tool_only = json!([
            {"role": "assistant", "parts": [{"type": "tool_call", "id": "c1", "name": "get_weather", "arguments": {}}]}
        ]);
        assert_eq!(assistant_message_text(&tool_only), None);
        assert!(!is_chat_message_list(&json!([{"id": 1}, {"id": 2}])));
    }
}
