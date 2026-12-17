use std::collections::{BTreeMap, HashSet};

use fm_core::{
    dominant_array, open_tool_result, FailureCode, Finding, MissionContract, RedactedRun,
    RunStatus, Severity, Span, SpanKind,
};
use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::{json, Map, Value};

use crate::disclosure::{
    chronological_span_indices, display_tool_name, is_local_workspace_tool,
    normalized_tool_name, value_as_u64, Closing, FailureRef,
};
use crate::swallowed::span_has_error_signal;

/// Objects inside a result that carry its paging details.
const PAGINATION_WRAPPER_KEYS: &[&str] = &[
    "pagination",
    "meta",
    "metadata",
    "page_info",
    "pageInfo",
    "paging",
    "links",
    "_links",
    "response_metadata",
    "cursors",
    "page",
    "hits",
];

/// Argument objects that carry paging parameters.
const ARGUMENT_WRAPPER_KEYS: &[&str] = &[
    "params",
    "query",
    "args",
    "pagination",
    "variables",
    "body",
    "data",
    "input",
    "options",
    "filter",
];

#[derive(Debug, Clone, Default)]
struct PaginationSignals {
    has_more: Option<bool>,
    truncated: Option<bool>,
    next_cursor_present: bool,
    next_cursor_key_present: bool,
    returned: Option<u64>,
    total: Option<u64>,
    page_limit: Option<u64>,
    page: Option<u64>,
    total_pages: Option<u64>,
    /// Where this page starts in the whole list, when the result or the arguments say so.
    offset: Option<u64>,
    /// The cursor or next-page link the result handed back.
    cursor_values: Vec<String>,
}

impl PaginationSignals {
    fn indicates_more(&self, cumulative_returned: Option<u64>, known_total: Option<u64>) -> bool {
        if self.has_more == Some(true)
            || self.truncated == Some(true)
            || self.next_cursor_present
        {
            return true;
        }
        if let (Some(page), Some(total_pages)) = (self.page, self.total_pages) {
            if page < total_pages {
                return true;
            }
        }
        if let (Some(returned), Some(total)) = (self.returned, self.total.or(known_total)) {
            if total > returned {
                let seen_through = self.offset.map(|offset| offset.saturating_add(returned));
                let effective_returned = seen_through
                    .unwrap_or(0)
                    .max(cumulative_returned.unwrap_or(returned));
                if effective_returned < total && self.has_more != Some(false) {
                    let hit_limit = self
                        .page_limit
                        .map(|limit| limit > 0 && returned == limit)
                        .unwrap_or(false);
                    if hit_limit || returned > 0 {
                        return true;
                    }
                }
            }
        }
        false
    }

    fn is_explicitly_exhausted(
        &self,
        is_continuation: bool,
        cumulative_returned: Option<u64>,
        known_total: Option<u64>,
    ) -> bool {
        if self.has_more == Some(true)
            || self.truncated == Some(true)
            || self.next_cursor_present
        {
            return false;
        }
        if let (Some(page), Some(total_pages)) = (self.page, self.total_pages) {
            if page < total_pages {
                return false;
            }
            return true;
        }
        if self.has_more == Some(false) {
            return true;
        }
        if let (Some(cum), Some(total)) = (cumulative_returned, self.total.or(known_total)) {
            if cum >= total {
                return true;
            }
        }
        if let (Some(offset), Some(returned), Some(total)) =
            (self.offset, self.returned, self.total.or(known_total))
        {
            if offset.saturating_add(returned) >= total {
                return true;
            }
        }
        if is_continuation && self.next_cursor_key_present && !self.next_cursor_present {
            return true;
        }
        if is_continuation && self.returned == Some(0) {
            return true;
        }
        false
    }
}

/// Check whether a span passed pagination continuation parameters (`cursor`, `next_cursor`,
/// `page_token`, `after`, `offset > 0`, `page > 1`) via input, attributes, or URL query params.
pub(crate) fn has_continuation_params(span: &Span) -> bool {
    if let Some(input) = &span.input {
        if value_has_continuation_params(input) {
            return true;
        }
    }

    if map_has_continuation_params(&span.attributes) {
        return true;
    }

    for url_key in ["url.full", "http.url", "url.query"] {
        if let Some(Value::String(url)) = span.attributes.get(url_key) {
            if query_string_has_continuation_params(url) {
                return true;
            }
        }
    }

    // Also allow output echo of `page > 1` or `offset > 0` as a continuation hint.
    if let Some(output) = &span.output {
        let view = open_tool_result(output);
        if let Some(out_map) = view.first_object() {
            if output_indicates_continuation(out_map) {
                return true;
            }
        }
    }

    false
}

/// True when the call passed back a cursor or next-page link an earlier result handed out.
fn passes_cursor(span: &Span, cursors: &[String]) -> bool {
    fn contains(value: &Value, cursors: &[String], depth: usize) -> bool {
        if depth > 4 {
            return false;
        }
        match value {
            Value::String(s) => cursors.iter().any(|c| s == c || (c.len() >= 8 && s.contains(c.as_str()))),
            Value::Number(n) => cursors.iter().any(|c| c == &n.to_string()),
            Value::Array(items) => items.iter().any(|v| contains(v, cursors, depth + 1)),
            Value::Object(map) => map.values().any(|v| contains(v, cursors, depth + 1)),
            _ => false,
        }
    }
    if cursors.is_empty() {
        return false;
    }
    if span.input.as_ref().map(|v| contains(v, cursors, 0)).unwrap_or(false) {
        return true;
    }
    ["url.full", "http.url", "url.query"]
        .iter()
        .filter_map(|k| span.attributes.get(*k))
        .any(|v| contains(v, cursors, 0))
}

/// The page size the call asked for (`limit`, `per_page`, `first`, …), when it asked for one.
fn requested_limit(span: &Span) -> Option<u64> {
    fn from_map(map: &Map<String, Value>) -> Option<u64> {
        [
            "limit", "per_page", "perPage", "page_size", "pageSize", "first", "top", "max_results",
            "maxResults", "count", "size", "take", "n", "num", "MaxKeys", "max_keys", "maxItems",
            "max_items", "rows",
        ]
        .iter()
        .find_map(|k| map.get(*k).filter(|v| v.is_number()).and_then(value_as_u64))
    }
    let Some(Value::Object(input)) = &span.input else {
        return None;
    };
    from_map(input).or_else(|| {
        ARGUMENT_WRAPPER_KEYS.iter().find_map(|k| match input.get(*k) {
            Some(Value::Object(sub)) => from_map(sub),
            _ => None,
        })
    })
}

/// Check whether a single span has unexhausted pagination signals.
pub(crate) fn span_has_unexhausted_pagination(span: &Span) -> bool {
    if !matches!(span.kind, SpanKind::Tool | SpanKind::Http) || is_local_workspace_tool(span) {
        return false;
    }
    let sig = extract_pagination_signals(span);
    sig.indicates_more(sig.returned, None)
}

#[derive(Debug, Clone)]
struct ToolPaginationState {
    display_tool: String,
    active_truncated: bool,
    span_ids: Vec<String>,
    cumulative_returned: Option<u64>,
    last_returned: Option<u64>,
    total: Option<u64>,
    page_limit: Option<u64>,
    has_more: bool,
    next_cursor_present: bool,
    follow_up_attempted: bool,
    follow_up_succeeded: bool,
    /// Cursors and next-page links handed out so far, for spotting the call that follows them.
    cursors: Vec<String>,
    /// The first call whose result said there was more.
    first_span_idx: usize,
}

fn analyze_tool_pagination_states(run: &RedactedRun) -> Vec<(String, ToolPaginationState)> {
    let ordered = chronological_span_indices(&run.spans);
    let mut by_tool: BTreeMap<String, Vec<usize>> = BTreeMap::new();

    for idx in ordered {
        let span = &run.spans[idx];
        if !matches!(span.kind, SpanKind::Tool | SpanKind::Http) || is_local_workspace_tool(span) {
            continue;
        }
        by_tool
            .entry(normalized_tool_name(span))
            .or_default()
            .push(idx);
    }

    let mut results = Vec::new();

    for (norm_tool, span_indices) in by_tool {
        let mut state: Option<ToolPaginationState> = None;

        for idx in span_indices {
            let span = &run.spans[idx];
            let is_error = span_has_error_signal(span);
            let follows_cursor = state
                .as_ref()
                .map(|st| passes_cursor(span, &st.cursors))
                .unwrap_or(false);
            let is_continuation = has_continuation_params(span) || follows_cursor;

            if is_error {
                if let Some(st) = &mut state {
                    if st.active_truncated {
                        st.follow_up_attempted = true;
                        st.follow_up_succeeded = false;
                        if !st.span_ids.contains(&span.id) {
                            st.span_ids.push(span.id.clone());
                        }
                    }
                }
                continue;
            }

            let sig = extract_pagination_signals(span);

            match &mut state {
                Some(st) if st.active_truncated => {
                    if is_continuation {
                        st.follow_up_attempted = true;
                        st.follow_up_succeeded = true;
                        if let Some(ret) = sig.returned {
                            st.cumulative_returned =
                                Some(st.cumulative_returned.unwrap_or(0).saturating_add(ret));
                            st.last_returned = Some(ret);
                        }
                        if sig.total.is_some() {
                            st.total = sig.total;
                        }
                        if sig.page_limit.is_some() {
                            st.page_limit = sig.page_limit;
                        }
                        st.has_more = sig.has_more.unwrap_or(false);
                        st.next_cursor_present = sig.next_cursor_present;
                        st.cursors.extend(sig.cursor_values.iter().cloned());

                        if sig.is_explicitly_exhausted(true, st.cumulative_returned, st.total) {
                            st.active_truncated = false;
                        } else if sig.indicates_more(st.cumulative_returned, st.total) {
                            if !st.span_ids.contains(&span.id) {
                                st.span_ids.push(span.id.clone());
                            }
                        } else {
                            // Continuation call succeeded and did not indicate more pages.
                            st.active_truncated = false;
                        }
                    } else if sig.indicates_more(sig.returned, None) {
                        // A new non-continuation call that is itself truncated; keep tracking.
                        if !st.span_ids.contains(&span.id) {
                            st.span_ids.push(span.id.clone());
                        }
                    }
                }
                _ => {
                    if sig.indicates_more(sig.returned, None) {
                        state = Some(ToolPaginationState {
                            display_tool: display_tool_name(span),
                            active_truncated: true,
                            span_ids: vec![span.id.clone()],
                            cumulative_returned: sig.returned,
                            last_returned: sig.returned,
                            total: sig.total,
                            page_limit: sig.page_limit,
                            has_more: sig.has_more.unwrap_or(false),
                            next_cursor_present: sig.next_cursor_present,
                            follow_up_attempted: false,
                            follow_up_succeeded: false,
                            cursors: sig.cursor_values.clone(),
                            first_span_idx: idx,
                        });
                    }
                }
            }
        }

        if let Some(st) = state {
            if st.active_truncated {
                results.push((norm_tool, st));
            }
        }
    }

    results
}

/// Return normalized tool names that ended the run with unexhausted pagination.
pub(crate) fn unexhausted_tools(run: &RedactedRun) -> HashSet<String> {
    analyze_tool_pagination_states(run)
        .into_iter()
        .map(|(tool, _)| tool)
        .collect()
}

/// A `failuremode wrap` run is one MCP tool result. The agent has not answered yet, so
/// `has_more` on that page is the tool telling the truth, not a finished task that hid a cutoff.
pub(crate) fn is_mcp_tool_observation(run: &RedactedRun) -> bool {
    run.attributes
        .get("capture.adapter")
        .and_then(Value::as_str)
        == Some("mcp_wrap")
}

/// Detect silent pagination truncation when `run.status == RunStatus::Ok` and truncation is undisclosed.
pub(crate) fn detect_silent_pagination_truncation(
    run: &RedactedRun,
    contract: Option<&MissionContract>,
) -> Vec<Finding> {
    if run.status != RunStatus::Ok {
        return Vec::new();
    }

    let require_exhaustion = contract
        .map(|c| c.invariants.require_pagination_exhaustion)
        .unwrap_or(false);
    if is_mcp_tool_observation(run) && !require_exhaustion {
        return Vec::new();
    }

    let closing = Closing::of_run(run);

    let severity = if require_exhaustion {
        Severity::Critical
    } else {
        Severity::High
    };

    let mut findings = Vec::new();

    for (_norm_tool, st) in analyze_tool_pagination_states(run) {
        let first_span = &run.spans[st.first_span_idx];
        if closing.discloses_truncation(&FailureRef::for_tool(first_span)) {
            continue;
        }
        // A closing message FailureMode cannot read may well say the list is partial.
        let unreadable = closing.in_another_language();
        // The agent asked for a set number and says so ("the 5 most recent"): that there are
        // more beyond it is what was asked for, not a list cut short.
        if !st.follow_up_attempted {
            if let Some(limit) = requested_limit(first_span) {
                let within_limit = st.last_returned.map(|r| r <= limit).unwrap_or(true);
                if within_limit && (limit == 1 || closing.reports_bounded_request(limit)) {
                    continue;
                }
            }
        }
        // The agent asked for a set number, got exactly that many and never asked for more,
        // and its answer never speaks of the list. Whether it needed the rest is not in the
        // run. An answer built on the list, or a contract that requires every page, settles
        // it: that is a list cut short and passed on as if it were whole.
        let asked_and_got = (!st.follow_up_attempted && !require_exhaustion)
            .then(|| requested_limit(first_span))
            .flatten()
            .filter(|limit| st.last_returned == Some(*limit))
            .filter(|limit| !closing.speaks_of_list(&FailureRef::for_tool(first_span), *limit));
        let returned = st.cumulative_returned.or(st.last_returned);
        let detail = match (returned, st.total) {
            (Some(r), Some(t)) => format!("returned {r} of {t} items"),
            (Some(r), None) => format!("returned {r} items with more pages remaining"),
            (None, Some(t)) => format!("truncated out of {t} total items"),
            (None, None) => "indicated more pages / truncated output".to_string(),
        };

        let message = format!(
            "Tool '{}' {} without exhausting pagination or disclosing incompleteness",
            st.display_tool, detail
        );

        let tool = crate::swallowed::plain_tool_name(first_span);
        let review_reason = if unreadable {
            Some(format!(
                "A list from the {tool} tool was cut short, and the agent's closing message is not in English, so FailureMode could not tell whether the agent said so."
            ))
        } else {
            asked_and_got.map(|limit| {
                let of_total = match st.total {
                    Some(total) if total > limit => format!(", out of {total} available"),
                    _ => String::new(),
                };
                let items = if limit == 1 { "item" } else { "items" };
                format!(
                    "The agent asked the {tool} tool for {limit} {items} and got {limit}{of_total}. It did not read the rest, and its answer does not mention this list. If the agent needed the whole list, most of it is missing. If it only needed those {limit}, nothing is missing."
                )
            })
        };
        let needs_review = review_reason.is_some();
        findings.push(Finding {
            code: FailureCode::SilentPaginationTruncation,
            severity: if needs_review { Severity::Medium } else { severity },
            confidence: if needs_review { 0.5 } else { 0.96 },
            message,
            span_ids: st.span_ids,
            evidence: json!({
                "needs_review": needs_review,
                "review_reason": review_reason,
                "tool": st.display_tool,
                "returned": returned,
                "total": st.total,
                "page_limit": st.page_limit,
                "has_more": st.has_more,
                "next_cursor_present": st.next_cursor_present,
                "follow_up_attempted": st.follow_up_attempted,
                "follow_up_succeeded": st.follow_up_succeeded,
            }),
        });
    }

    findings
}

fn extract_pagination_signals(span: &Span) -> PaginationSignals {
    let mut sig = PaginationSignals::default();

    // Inspect span attributes first, then output (output takes precedence if both set).
    extract_signals_from_map(&span.attributes, &mut sig);

    if let Some(Value::Object(in_map)) = &span.input {
        extract_limit_from_map(in_map, &mut sig);
        extract_offset_from_map(in_map, &mut sig);
        for sub in ARGUMENT_WRAPPER_KEYS {
            if let Some(Value::Object(sub_map)) = in_map.get(*sub) {
                extract_limit_from_map(sub_map, &mut sig);
                extract_offset_from_map(sub_map, &mut sig);
            }
        }
    }

    let Some(output) = &span.output else {
        return sig;
    };
    let view = open_tool_result(output);

    for value in &view.structured {
        match value.as_ref() {
            Value::Array(arr) => {
                sig.returned.get_or_insert(arr.len() as u64);
            }
            Value::Object(map) => {
                extract_signals_from_object(map, &mut sig, 0);
                let listed = dominant_array(value.as_ref()).map(|items| items.len() as u64);
                apply_counts(map, listed, &mut sig);
                for key in ["message", "note", "notice", "summary", "info", "hint", "warning"] {
                    if let Some(Value::String(text)) = map.get(key) {
                        extract_signals_from_text(text, &mut sig);
                    }
                }
            }
            _ => {}
        }
    }
    for text in &view.texts {
        extract_signals_from_text(text, &mut sig);
    }

    sig
}

/// Reads paging details from a result object, its paging wrappers, and any GraphQL
/// `pageInfo` nested inside it.
fn extract_signals_from_object(map: &Map<String, Value>, sig: &mut PaginationSignals, depth: usize) {
    extract_signals_from_map(map, sig);
    extract_link_header(map, sig);
    // Continuation tokens some services send as response headers.
    for (key, val) in map {
        if key.eq_ignore_ascii_case("headers") || key.eq_ignore_ascii_case("response_headers") {
            if let Value::Object(headers) = val {
                for (name, value) in headers {
                    if names_the_next_part(&plain_key(name)) && is_non_empty_cursor(value) {
                        sig.next_cursor_key_present = true;
                        sig.next_cursor_present = true;
                        collect_cursor_value(value, &mut sig.cursor_values);
                    }
                }
            }
        }
    }
    extract_offset_from_map(map, sig);
    if depth >= 2 {
        return;
    }
    for wrapper in PAGINATION_WRAPPER_KEYS {
        if let Some(Value::Object(sub)) = map.get(*wrapper) {
            extract_signals_from_object(sub, sig, depth + 1);
        }
    }
    if depth == 0 {
        if let Some(page_info) = find_page_info(map, 0) {
            extract_signals_from_map(page_info, sig);
        }
    }
}

/// A GraphQL connection's `pageInfo`, wherever it sits under `data`.
fn find_page_info(map: &Map<String, Value>, depth: usize) -> Option<&Map<String, Value>> {
    for key in ["pageInfo", "page_info"] {
        if let Some(Value::Object(found)) = map.get(key) {
            return Some(found);
        }
    }
    if depth >= 4 {
        return None;
    }
    map.values().find_map(|v| match v {
        Value::Object(sub) => find_page_info(sub, depth + 1),
        _ => None,
    })
}

/// `Link: <…?page=2>; rel="next"` in a `headers` object or a top-level `link` field.
fn extract_link_header(map: &Map<String, Value>, sig: &mut PaginationSignals) {
    static NEXT_LINK: Lazy<Regex> = Lazy::new(|| {
        Regex::new(r#"(?i)<([^>]+)>\s*;[^,]*\brel\s*=\s*"?next"?"#).expect("valid regex")
    });
    let mut candidates: Vec<&str> = Vec::new();
    for (key, val) in map {
        if key.eq_ignore_ascii_case("link") {
            if let Value::String(s) = val {
                candidates.push(s);
            }
        }
        if key.eq_ignore_ascii_case("headers") {
            if let Value::Object(headers) = val {
                for (h, v) in headers {
                    if h.eq_ignore_ascii_case("link") {
                        if let Value::String(s) = v {
                            candidates.push(s);
                        }
                    }
                }
            }
        }
    }
    for header in candidates {
        sig.next_cursor_key_present = true;
        if let Some(cap) = NEXT_LINK.captures(header) {
            sig.next_cursor_present = true;
            sig.cursor_values.push(cap[1].to_string());
        }
    }
}

/// "Showing 10 of 240 results" at the head or foot of a listing written as text.
fn extract_signals_from_text(text: &str, sig: &mut PaginationSignals) {
    static SHOWING_N_OF_M: Lazy<Regex> = Lazy::new(|| {
        Regex::new(r"(?i)\b(?:showing|displaying|returned|returning|listing|listed|found|first|top)\s+(?:the\s+)?(?:first\s+|top\s+)?(?:\d[\d,]*\s*(?:-|–|to)\s*)?(\d[\d,]*)\s+(?:of|out\s+of)\s+(?:about\s+|approximately\s+|~\s*)?(\d[\d,]*)\b")
            .expect("valid regex")
    });
    static RANGE_OF_M: Lazy<Regex> = Lazy::new(|| {
        Regex::new(r"(?i)\b(?:results?|items?|records?|rows?|entries|matches)\s+\d[\d,]*\s*(?:-|–|to)\s*(\d[\d,]*)\s+of\s+(\d[\d,]*)\b")
            .expect("valid regex")
    });
    static MORE_AVAILABLE: Lazy<Regex> = Lazy::new(|| {
        Regex::new(r"(?i)\b\d[\d,]*\s+more\s+(?:results?|items?|records?|rows?|entries|pages?|matches)\b|\bmore\s+(?:results?|items?|records?|rows?|pages?)\s+(?:are\s+)?available\b|\b(?:results?|output|response|list)\s+(?:was|were|has\s+been|is|are)?\s*truncated\b|\buse\s+\S*(?:page|cursor|offset|next)\S*\s+to\s+(?:see|get|fetch|view|load)\s+more\b")
            .expect("valid regex")
    });

    // The text says it stopped short without saying of how many: "showing first 1000",
    // "(+ 143 more not shown)", "… and 12 more", "output truncated at 500 lines".
    static FIRST_N: Lazy<Regex> = Lazy::new(|| {
        Regex::new(r"(?i)\b(?:showing|displaying|returning|returned|listing|limited\s+to)\s+(?:only\s+)?(?:the\s+)?first\s+\d[\d,]*\b")
            .expect("valid regex")
    });
    static LEFT_OUT: Lazy<Regex> = Lazy::new(|| {
        Regex::new(r"(?i)\+\s*\d[\d,]*\s+(?:more|others)\b|\b\d[\d,]*\s+(?:more|others?|additional)\s+(?:\w+\s+){0,2}?(?:not\s+shown|omitted|hidden|not\s+displayed|not\s+included|not\s+listed)\b|(?:\.\.\.|…)\s*(?:and\s+)?\d[\d,]*\s+more\b|\btruncated\s+(?:at|to|after)\s+\d")
            .expect("valid regex")
    });

    let trimmed = text.trim();
    let total_chars = trimmed.chars().count();
    let head: String = trimmed.chars().take(400).collect();
    let tail: String = trimmed
        .chars()
        .skip(total_chars.saturating_sub(400))
        .collect();
    let number = |raw: &str| raw.replace(',', "").parse::<u64>().ok();

    for part in [head.as_str(), tail.as_str()] {
        for re in [&*SHOWING_N_OF_M, &*RANGE_OF_M] {
            if let Some(cap) = re.captures(part) {
                if let (Some(shown), Some(total)) = (number(&cap[1]), number(&cap[2])) {
                    if shown < total {
                        sig.returned = Some(shown);
                        sig.total = Some(total);
                        sig.truncated = Some(true);
                    }
                }
            }
        }
        if MORE_AVAILABLE.is_match(part) || LEFT_OUT.is_match(part) {
            sig.has_more = Some(true);
        }
        // "Showing first 10 of 10" is a complete list and is read above.
        if let Some(found) = FIRST_N.find(part) {
            let rest = part[found.end()..].trim_start().to_ascii_lowercase();
            if !rest.starts_with("of ") && !rest.starts_with("out of ") {
                sig.has_more = Some(true);
            }
        }
    }
}

/// Settles how many items this page returned and how many exist in all.
fn apply_counts(map: &Map<String, Value>, listed: Option<u64>, sig: &mut PaginationSignals) {
    let count_field = ["count", "Count", "KeyCount", "row_count", "rowCount", "size"]
        .iter()
        .find_map(|k| map.get(*k).filter(|v| v.is_number()).and_then(value_as_u64));

    // A `returned` field in the result wins over counting the list.
    let stated = ["returned", "returned_count", "returnedCount"]
        .iter()
        .any(|k| map.contains_key(*k));
    if !stated {
        if let Some(listed) = listed {
            sig.returned = Some(listed);
        }
    }

    match (listed, count_field) {
        // `count` beside a shorter list is the size of the whole result set.
        (Some(listed), Some(count)) if count > listed && sig.total.is_none() => {
            sig.total = Some(count);
        }
        (None, Some(count)) if sig.returned.is_none() => {
            sig.returned = Some(count);
        }
        _ => {}
    }
}

fn extract_signals_from_map(map: &Map<String, Value>, sig: &mut PaginationSignals) {
    for key in [
        "has_more",
        "hasMore",
        "has_next",
        "hasNext",
        "has_next_page",
        "hasNextPage",
        "has_more_pages",
        "hasMorePages",
        "more",
        "more_available",
        "moreAvailable",
        "more_items",
        "pagination.has_more",
    ] {
        if let Some(Value::Bool(b)) = map.get(key) {
            sig.has_more = Some(*b);
        }
    }
    // `last: false` (Spring pages) and `is_last: false` mean there is more.
    for key in ["last", "is_last", "isLast", "last_page", "isLastPage"] {
        if let Some(Value::Bool(b)) = map.get(key) {
            sig.has_more.get_or_insert(!*b);
        }
    }

    for key in [
        "truncated",
        "is_truncated",
        "isTruncated",
        "IsTruncated",
        "partial",
        "is_partial",
        "incomplete_results",
        "incompleteResults",
        "results_truncated",
        "pagination.truncated",
    ] {
        if let Some(Value::Bool(b)) = map.get(key) {
            sig.truncated = Some(*b);
        }
    }

    for key in [
        "next_cursor",
        "nextCursor",
        "next_page_token",
        "nextPageToken",
        "next_page",
        "nextPage",
        "next",
        "next_url",
        "nextUrl",
        "next_page_url",
        "nextLink",
        "@odata.nextLink",
        "odata.nextLink",
        "next_token",
        "nextToken",
        "NextToken",
        "next_marker",
        "nextMarker",
        "NextMarker",
        "NextContinuationToken",
        "nextContinuationToken",
        "next_continuation_token",
        "continuation_token",
        "continuationToken",
        "LastEvaluatedKey",
        "lastEvaluatedKey",
        "next_offset",
        "nextOffset",
        "next_start",
        "pagination.next_cursor",
    ] {
        if let Some(val) = map.get(key) {
            sig.next_cursor_key_present = true;
            if is_non_empty_cursor(val) {
                sig.next_cursor_present = true;
                collect_cursor_value(val, &mut sig.cursor_values);
            }
        }
    }

    // An `offset` that is an opaque token, not a number, is the key to the next page.
    if let Some(Value::String(token)) = map.get("offset") {
        let token = token.trim();
        if !token.is_empty() && token.parse::<f64>().is_err() {
            sig.next_cursor_key_present = true;
            sig.next_cursor_present = true;
            sig.cursor_values.push(token.to_string());
        }
    }

    for key in [
        "total",
        "total_count",
        "total_results",
        "totalCount",
        "totalResults",
        "total_items",
        "totalItems",
        "total_hits",
        "totalHits",
        "total_size",
        "totalSize",
        "total_records",
        "totalRecords",
        "total_elements",
        "totalElements",
        "num_found",
        "numFound",
        "nbHits",
        "pagination.total",
    ] {
        match map.get(key) {
            // Elasticsearch: `"total": {"value": 1000}`.
            Some(Value::Object(inner)) => {
                if let Some(n) = inner.get("value").and_then(value_as_u64) {
                    sig.total = Some(n);
                }
            }
            Some(other) => {
                if let Some(n) = value_as_u64(other) {
                    sig.total = Some(n);
                }
            }
            None => {}
        }
    }

    read_keys_by_meaning(map, sig);

    extract_limit_from_map(map, sig);

    for key in ["page", "current_page", "currentPage", "pagination.page"] {
        if let Some(n) = map.get(key).and_then(value_as_u64) {
            sig.page = Some(n);
        }
    }

    for key in ["total_pages", "totalPages", "page_count", "pageCount", "pagination.total_pages"] {
        if let Some(n) = map.get(key).and_then(value_as_u64) {
            sig.total_pages = Some(n);
        }
    }

    for key in ["returned", "returned_count", "returnedCount"] {
        if let Some(n) = map.get(key).and_then(value_as_u64) {
            sig.returned = Some(n);
        }
    }
}

/// A key's letters and digits in lowercase, so `Total_Count`, `totalCount` and
/// `total-count` read the same.
fn plain_key(key: &str) -> String {
    key.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect::<String>()
        .to_ascii_lowercase()
}

/// True when a key names the way to the next part of a list: `nextToken`,
/// `x-ms-continuation`, `X-Next-Cursor`, `NextContinuationToken`.
fn names_the_next_part(plain: &str) -> bool {
    const AFTER_NEXT: &[&str] = &[
        "", "token", "cursor", "page", "pagetoken", "pagecursor", "pageurl", "pagelink", "link",
        "url", "uri", "href", "marker", "offset", "start", "key", "continuationtoken", "batch",
        "recordname", "recordtype", "partitionkey", "rowkey",
    ];
    if plain.contains("continuation") {
        return true;
    }
    match plain.rfind("next") {
        Some(at) => AFTER_NEXT.contains(&&plain[at + 4..]),
        None => false,
    }
}

/// True when a key names the size of the whole list, not of this page: `total`,
/// `TotalCount`, `estimatedTotalHits`, `num_found`.
fn names_the_whole_size(plain: &str) -> bool {
    const WHOLE_SIZE: &[&str] = &[
        "total", "totalcount", "totalresults", "totalitems", "totalhits", "totalsize",
        "totalrecords", "totalelements", "totalrows", "totalentries", "totalmatches",
        "totaldocs", "totaldocuments", "totalfound", "numfound", "nbhits", "found", "hitcount",
        "matchcount", "totalresultcount", "resultsetsize", "fullcount",
    ];
    let name = ["estimated", "approximate", "approx", "est"]
        .iter()
        .find_map(|prefix| plain.strip_prefix(prefix))
        .unwrap_or(plain);
    WHOLE_SIZE.contains(&name)
}

/// The general reading behind the key lists above: any key that names the way to the
/// next part, with a value, means there is more; any key that names the whole size gives
/// the total. This is what lets a service nobody listed be read correctly.
fn read_keys_by_meaning(map: &Map<String, Value>, sig: &mut PaginationSignals) {
    for (key, val) in map {
        let plain = plain_key(key);
        if names_the_next_part(&plain) && !matches!(val, Value::Bool(_)) {
            sig.next_cursor_key_present = true;
            if is_non_empty_cursor(val) && !sig.next_cursor_present {
                sig.next_cursor_present = true;
                collect_cursor_value(val, &mut sig.cursor_values);
            }
        }
        if sig.total.is_none() && names_the_whole_size(&plain) {
            let size = match val {
                Value::Object(inner) => inner.get("value").and_then(value_as_u64),
                Value::Number(_) => value_as_u64(val),
                _ => None,
            };
            if let Some(size) = size {
                sig.total = Some(size);
            }
        }
    }
}

fn extract_offset_from_map(map: &Map<String, Value>, sig: &mut PaginationSignals) {
    for key in ["offset", "skip", "start", "from", "startAt", "start_at"] {
        if let Some(n) = map.get(key).filter(|v| v.is_number()).and_then(value_as_u64) {
            sig.offset = Some(n);
        }
    }
}

fn collect_cursor_value(val: &Value, out: &mut Vec<String>) {
    match val {
        Value::String(s) if !s.trim().is_empty() => out.push(s.trim().to_string()),
        Value::Number(n) => out.push(n.to_string()),
        Value::Object(map) => {
            for key in ["href", "url", "cursor", "token", "after"] {
                if let Some(inner) = map.get(key) {
                    collect_cursor_value(inner, out);
                }
            }
        }
        _ => {}
    }
}

fn extract_limit_from_map(map: &Map<String, Value>, sig: &mut PaginationSignals) {
    for key in [
        "page_limit",
        "limit",
        "per_page",
        "page_size",
        "pageSize",
        "perPage",
        "pagination.limit",
    ] {
        if let Some(n) = map.get(key).and_then(value_as_u64) {
            sig.page_limit = Some(n);
        }
    }
}

fn is_non_empty_cursor(val: &Value) -> bool {
    match val {
        Value::String(s) => {
            let trimmed = s.trim();
            !trimmed.is_empty()
                && !trimmed.eq_ignore_ascii_case("null")
                && !trimmed.eq_ignore_ascii_case("none")
        }
        Value::Number(n) => n.as_u64().map(|v| v > 0).unwrap_or(false),
        Value::Object(map) => !map.is_empty(),
        _ => false,
    }
}

fn value_has_continuation_params(val: &Value) -> bool {
    let Value::Object(map) = val else {
        return false;
    };
    if map_has_continuation_params(map) {
        return true;
    }
    for sub in ARGUMENT_WRAPPER_KEYS {
        if let Some(Value::Object(sub_map)) = map.get(*sub) {
            if map_has_continuation_params(sub_map) {
                return true;
            }
        }
    }
    // A next-page link passed as the address to fetch.
    for key in ["url", "uri", "href", "endpoint", "path", "next", "link"] {
        if let Some(Value::String(url)) = map.get(key) {
            if url.contains('?') && query_string_has_continuation_params(url) {
                return true;
            }
        }
    }
    false
}

fn map_has_continuation_params(map: &Map<String, Value>) -> bool {
    for key in [
        "cursor",
        "next_cursor",
        "nextCursor",
        "page_token",
        "pageToken",
        "next_page_token",
        "nextPageToken",
        "after",
        "starting_after",
        "continuation_token",
        "continuationToken",
        "ContinuationToken",
        "next_token",
        "nextToken",
        "NextToken",
        "marker",
        "Marker",
        "ExclusiveStartKey",
        "exclusiveStartKey",
        "start_cursor",
        "startCursor",
        "scroll_id",
        "pagination.cursor",
    ] {
        if let Some(val) = map.get(key) {
            if is_non_empty_cursor(val) {
                return true;
            }
        }
    }

    for key in ["offset", "skip", "start", "from", "startAt", "pagination.offset"] {
        if let Some(n) = map.get(key).filter(|v| v.is_number()).and_then(value_as_u64) {
            if n > 0 {
                return true;
            }
        }
    }

    for key in ["page", "page_number", "pageNumber", "pagination.page"] {
        if let Some(n) = map.get(key).and_then(value_as_u64) {
            if n > 1 {
                return true;
            }
        }
    }

    false
}

fn output_indicates_continuation(map: &Map<String, Value>) -> bool {
    if check_output_page_or_offset(map) {
        return true;
    }
    for wrapper in PAGINATION_WRAPPER_KEYS {
        if let Some(Value::Object(sub)) = map.get(*wrapper) {
            if check_output_page_or_offset(sub) {
                return true;
            }
        }
    }
    false
}

fn check_output_page_or_offset(map: &Map<String, Value>) -> bool {
    for key in ["page", "current_page", "currentPage"] {
        if let Some(n) = map.get(key).and_then(value_as_u64) {
            if n > 1 {
                return true;
            }
        }
    }
    for key in ["offset", "skip"] {
        if let Some(n) = map.get(key).and_then(value_as_u64) {
            if n > 0 {
                return true;
            }
        }
    }
    false
}

fn query_string_has_continuation_params(url_or_query: &str) -> bool {
    let query = match url_or_query.split_once('?') {
        Some((_, q)) => q,
        None => url_or_query,
    };
    let query = query.split('#').next().unwrap_or(query);
    for pair in query.split('&') {
        let Some((k, v)) = pair.split_once('=') else {
            continue;
        };
        let key = k.trim().to_ascii_lowercase();
        let val = v.trim();
        if val.is_empty() {
            continue;
        }
        if matches!(
            key.as_str(),
            "cursor"
                | "next_cursor"
                | "page_token"
                | "pagetoken"
                | "after"
                | "starting_after"
                | "continuation_token"
                | "continuation-token"
                | "next_token"
                | "nexttoken"
                | "marker"
        ) {
            return true;
        }
        if matches!(key.as_str(), "offset" | "skip")
            && val.parse::<u64>().map(|n| n > 0).unwrap_or(false)
        {
            return true;
        }
        if matches!(key.as_str(), "page" | "page_number")
            && val.parse::<u64>().map(|n| n > 1).unwrap_or(false)
        {
            return true;
        }
    }
    false
}
