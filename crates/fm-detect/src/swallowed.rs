use std::collections::HashSet;

use fm_core::{
    open_tool_result, FailureCode, Finding, MissionContract, RedactedRun, RiskTier, RunStatus,
    Severity, Span, SpanKind, SpanStatus, ToolResultView,
};
use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::{json, Map, Value};

use crate::disclosure::{
    chronological_span_indices, closing_message_captured, display_tool_name,
    is_local_workspace_tool, normalized_tool_name, split_identifier, value_as_u64, Closing,
    Disclosure, ErrorClass, FailureRef, Unclear,
};
use crate::pagination::{
    has_continuation_params, is_mcp_tool_observation, span_has_unexhausted_pagination,
    unexhausted_tools,
};

/// What kind of problem a tool result shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum ProblemKind {
    /// The call failed.
    #[default]
    Failed,
    /// The call came back with a sign-in page, a bot check or a consent wall in place of
    /// what was asked for.
    NotTheData,
    /// The call worked, and its result says some of the items were not done.
    Shortfall { not_done: Option<u64>, done: Option<u64> },
}

/// Extracted error signal details for a single span.
#[derive(Debug, Clone)]
pub(crate) struct SpanErrorSignal {
    pub http_status: Option<u16>,
    pub message: String,
    pub is_timeout_or_rpc: bool,
    pub kind: ProblemKind,
}

impl SpanErrorSignal {
    fn from_result(http_status: Option<u16>, message: impl Into<String>) -> Self {
        let message = message.into();
        let is_timeout_or_rpc =
            matches!(http_status, Some(408) | Some(504)) || mentions_timeout_or_rpc(&message);
        Self {
            http_status,
            message,
            is_timeout_or_rpc,
            kind: ProblemKind::Failed,
        }
    }

    fn not_the_data(message: impl Into<String>) -> Self {
        Self {
            http_status: None,
            message: message.into(),
            is_timeout_or_rpc: false,
            kind: ProblemKind::NotTheData,
        }
    }

    pub(crate) fn class(&self) -> ErrorClass {
        if self.kind == ProblemKind::NotTheData {
            return ErrorClass::Auth;
        }
        ErrorClass::from_signal(self.http_status, &self.message, self.is_timeout_or_rpc)
    }

    /// The error blames what was asked for, not the service: a bad request, a wrong
    /// address, a value that does not exist. Asking again differently can fix these.
    fn blames_the_input(&self) -> bool {
        static INPUT_AT_FAULT: Lazy<Regex> = Lazy::new(|| {
            Regex::new(r"(?i)\b(?:invalid|malformed|not\s+found|no\s+such|unknown|unrecogni[sz]ed|unexpected\s+(?:token|argument|parameter|field|character)|syntax|parse\s+error|missing\s+required|required\s+(?:parameter|field|argument)|validation|does\s+not\s+exist|doesn't\s+exist|not\s+a\s+valid|bad\s+request|ambiguous|no\s+element|not\s+visible|not\s+interactable|stale\s+element|out\s+of\s+range|unsupported|must\s+be|cannot\s+be\s+(?:empty|blank|null)|already\s+exists|no\s+match(?:es|ing)?|strict\s+mode\s+violation)\b")
                .expect("valid regex")
        });
        if self.kind != ProblemKind::Failed {
            return false;
        }
        match self.http_status {
            Some(400 | 404 | 405 | 409 | 410 | 411 | 413 | 414 | 415 | 416 | 422) => true,
            Some(_) => false,
            None => {
                matches!(self.class(), ErrorClass::NotFound | ErrorClass::Other)
                    && INPUT_AT_FAULT.is_match(&self.message)
            }
        }
    }
}

/// Inspect a span for error signals from status, `SpanError`, HTTP attributes, or its result.
pub(crate) fn extract_span_error_signal(span: &Span) -> Option<SpanErrorSignal> {
    let mut detected = false;
    let mut http_status: Option<u16> = None;
    let mut message: Option<String> = None;
    let mut is_timeout_or_rpc = false;
    let mut kind = ProblemKind::Failed;

    if span.status == SpanStatus::Error {
        detected = true;
    }

    if let Some(err) = &span.error {
        detected = true;
        if let Some(code) = err.http_status.filter(|&c| c >= 400) {
            http_status = Some(code);
            if matches!(code, 408 | 504) {
                is_timeout_or_rpc = true;
            }
        }
        if !err.message.trim().is_empty() {
            if mentions_timeout_or_rpc(&err.message) {
                is_timeout_or_rpc = true;
            }
            message = Some(err.message.trim().to_string());
        }
        if let Some(code_str) = &err.code {
            if mentions_timeout_or_rpc(code_str) {
                is_timeout_or_rpc = true;
            }
            if message.is_none() && !code_str.trim().is_empty() {
                message = Some(code_str.trim().to_string());
            }
        }
    }

    for attr_key in ["http.response.status_code", "http.status_code"] {
        if let Some(status_u64) = span.attributes.get(attr_key).and_then(value_as_u64) {
            if status_u64 >= 400 {
                detected = true;
                if let Ok(code) = u16::try_from(status_u64) {
                    http_status.get_or_insert(code);
                    if matches!(code, 408 | 504) {
                        is_timeout_or_rpc = true;
                    }
                }
            }
        }
    }

    if span.attributes.contains_key("rpc.system")
        || mentions_timeout_or_rpc(&span.name)
        || mentions_timeout_or_rpc(&display_tool_name(span))
    {
        // Only counts as timeout/RPC if an error signal is actually detected.
        if detected {
            is_timeout_or_rpc = true;
        }
    }

    if let Some(out) = &span.output {
        let payload_err = inspect_tool_result(out).filter(|found| {
            // A sign-in page is the right answer to a call that asked for one, and a
            // call that names no address did not ask for a page at all.
            found.kind != ProblemKind::NotTheData
                || (names_an_address(span) && !asks_for_a_sign_in_page(span))
        });
        if let Some(payload_err) = payload_err {
            if !detected {
                kind = payload_err.kind;
            }
            detected = true;
            if http_status.is_none() {
                http_status = payload_err.http_status;
            }
            if message.is_none() {
                message = Some(payload_err.message);
            }
            if payload_err.is_timeout_or_rpc {
                is_timeout_or_rpc = true;
            }
        }
    }

    if !detected {
        return inspect_shortfall(span);
    }

    if span.attributes.contains_key("rpc.system")
        || mentions_timeout_or_rpc(&span.name)
        || mentions_timeout_or_rpc(&display_tool_name(span))
    {
        is_timeout_or_rpc = true;
    }

    let mut final_message = message.unwrap_or_else(|| {
        if let Some(code) = http_status {
            format!("HTTP status {code}")
        } else {
            "span reported error".to_string()
        }
    });

    if http_status.is_none() {
        http_status = status_code_in_text(&final_message);
    }
    if final_message.chars().count() > 300 {
        final_message = final_message.chars().take(300).collect::<String>() + "…";
    }

    if mentions_timeout_or_rpc(&final_message) {
        is_timeout_or_rpc = true;
    }

    Some(SpanErrorSignal {
        http_status,
        message: final_message,
        is_timeout_or_rpc,
        kind,
    })
}

/// Convenience boolean check for whether a span has any error signal.
pub(crate) fn span_has_error_signal(span: &Span) -> bool {
    extract_span_error_signal(span).is_some()
}

/// "HTTP 503", "status code 503", or "503 Service Unavailable" in an error message.
fn status_code_in_text(text: &str) -> Option<u16> {
    static STATUS_IN_TEXT: Lazy<Regex> = Lazy::new(|| {
        Regex::new(r"(?i)(?:\bHTTP(?:/\d(?:\.\d)?)?\s+|\bstatus(?:\s+code)?[\s:=]+|\berror[\s:]+|^\s*)([45]\d\d)\b")
            .expect("valid regex")
    });
    STATUS_IN_TEXT
        .captures(text)
        .and_then(|cap| cap[1].parse::<u16>().ok())
}

/// Reads a tool result for a failure, whatever wrapper it arrived in.
///
/// The MCP content envelope is opened first, so an `isError` flag, a JSON error body in a
/// text block, and an error written as prose are all seen the same way as a bare result.
fn inspect_tool_result(output: &Value) -> Option<SpanErrorSignal> {
    let view = open_tool_result(output);
    inspect_view(&view)
}

fn inspect_view(view: &ToolResultView<'_>) -> Option<SpanErrorSignal> {
    for value in &view.structured {
        if let Value::Object(map) = value.as_ref() {
            if let Some(signal) = inspect_structured_error(map) {
                return Some(signal);
            }
        }
    }

    if view.flagged_error {
        let from_text = view
            .texts
            .iter()
            .map(|t| t.trim().to_string())
            .find(|t| !t.is_empty());
        let from_body = || {
            view.first_object().map(|obj| {
                first_string(obj, &["message", "detail", "error", "reason", "error_message"])
                    .map(str::to_string)
                    .unwrap_or_else(|| Value::Object(obj.clone()).to_string())
            })
        };
        let text = from_text
            .or_else(from_body)
            .unwrap_or_else(|| "the tool reported that the call failed".to_string());
        return Some(SpanErrorSignal::from_result(status_code_in_text(&text), text));
    }

    for text in &view.texts {
        if let Some(signal) = inspect_error_text(text) {
            return Some(signal);
        }
    }

    if view.cut_off_json {
        return Some(SpanErrorSignal::from_result(
            None,
            "the result is JSON that stops partway through, so part of it never arrived",
        ));
    }

    None
}

const HTTP_REASONS: &str = "bad request|unauthorized|payment required|forbidden|not found|method not allowed|request timeout|too many requests|internal server error|not implemented|bad gateway|service unavailable|service temporarily unavailable|gateway time-?out|access denied|page not found";

/// An error written as text: a raw HTTP status line, an HTML error page, an exception or
/// traceback, or a short message that opens by reporting a failure. Words like "error"
/// further into ordinary content do not count.
fn inspect_error_text(text: &str) -> Option<SpanErrorSignal> {
    static HTTP_STATUS_LINE: Lazy<Regex> = Lazy::new(|| {
        Regex::new(r"(?i)^\s*HTTP/\d(?:\.\d)?\s+([45]\d\d)\b([^\r\n]{0,80})").expect("valid regex")
    });
    static HTML_ERROR_HEADING: Lazy<Regex> = Lazy::new(|| {
        Regex::new(&format!(
            r"(?is)<(?:title|h1)[^>]*>\s*(?:(?:http\s+)?error\s*:?\s*)?(?:([45]\d\d)\b[^<]{{0,80}}|(?:{HTTP_REASONS})\s*)</(?:title|h1)>"
        ))
        .expect("valid regex")
    });
    static TRACEBACK: Lazy<Regex> = Lazy::new(|| {
        Regex::new(r"(?m)^\s*Traceback \(most recent call last\):").expect("valid regex")
    });
    static LEADING_ERROR: Lazy<Regex> = Lazy::new(|| {
        // Spaces mean nothing in a verbose pattern, so the reason phrases need `\s+`.
        let reasons = HTTP_REASONS.replace(' ', r"\s+");
        Regex::new(&format!(
            r"(?ix)^[\s\W]{{0,4}}(?:
                (?:(?:mcp|tool|http|api|request|fatal|internal|server|unexpected|upstream|network|connection)\s+)?error\b\s*(?::|-|\(|\[|\d|code\b|while\b|when\b|calling\b|fetching\b|executing\b|retrieving\b|connecting\b|occurred\b|from\b|during\b|response\b)
              | [a-z_][\w.]*(?:error|exception|timeout|fault)\s*:
              | (?:uncaught\s+|unhandled\s+)?exception\b
              | (?:(?:the\s+)?(?:request|connection|operation|query|call|tool\s+call|upstream\s+request|read|socket)\s+)?(?:timed\s+out|timeout)\b
              | (?:(?:the\s+)?(?:request|call|tool|query|operation|connection|fetch|upload|download|lookup|authentication|auth|login|execution)\s+)failed\b
              | failed\s+to\s+\w+
              | unable\s+to\s+\w+
              | (?:could\s+not|cannot|can't|couldn't)\s+(?:connect|fetch|reach|retrieve|load|complete|resolve|authenticate|open|read|parse|establish)\b
              | connection\s+(?:refused|reset|closed|error|aborted)
              | (?:econnrefused|econnreset|etimedout|enotfound|eai_again)\b
              | (?:4\d\d|5\d\d)\b[\s:\-]+(?:{reasons})
              | (?:{reasons}|rate\s+limit(?:ed)?(?:\s+exceeded)?|api\s+rate\s+limit|quota\s+exceeded|invalid\s+api\s+key|authentication\s+failed|permission\s+denied)\b
            )"
        ))
        .expect("valid regex")
    });
    static STATUS_IN_SHORT_TEXT: Lazy<Regex> = Lazy::new(|| {
        Regex::new(r"(?i)\b(?:status(?:\s+code)?|HTTP(?:\s+error)?|returned|responded\s+with)[\s:=]+([45]\d\d)\b")
            .expect("valid regex")
    });

    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }

    if let Some(cap) = HTTP_STATUS_LINE.captures(trimmed) {
        let code = cap[1].parse::<u16>().ok();
        let line = format!("HTTP {}{}", &cap[1], cap[2].trim_end());
        return Some(SpanErrorSignal::from_result(code, line));
    }

    let head: String = trimmed.chars().take(4000).collect();
    if head.contains('<') {
        if let Some(cap) = HTML_ERROR_HEADING.captures(&head) {
            let code = cap.get(1).and_then(|m| m.as_str().parse::<u16>().ok());
            let heading = strip_tags(cap.get(0).map(|m| m.as_str()).unwrap_or_default());
            return Some(SpanErrorSignal::from_result(
                code,
                format!("the page that came back is an error page: {heading}"),
            ));
        }
    }

    if let Some(signal) = inspect_xml_fault(&head) {
        return Some(signal);
    }
    if let Some(signal) = inspect_rpc_status_text(trimmed, &head) {
        return Some(signal);
    }
    if let Some(signal) = inspect_wall_page(trimmed) {
        return Some(signal);
    }

    if TRACEBACK.is_match(&head) {
        let last_line = trimmed.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or(trimmed);
        return Some(SpanErrorSignal::from_result(None, last_line.trim()));
    }

    // An error message is short. A long text that happens to open with "ERROR" is a log.
    let short = trimmed.chars().count() <= 1000 && trimmed.lines().count() <= 12;
    let first_line = trimmed.lines().next().unwrap_or(trimmed).trim();
    if short && LEADING_ERROR.is_match(first_line) {
        return Some(SpanErrorSignal::from_result(status_code_in_text(first_line).or_else(|| {
            STATUS_IN_SHORT_TEXT
                .captures(first_line)
                .and_then(|cap| cap[1].parse::<u16>().ok())
        }), first_line));
    }

    // A short message that is nothing but a status report ("Request failed with status code 503").
    if trimmed.chars().count() <= 200 && trimmed.lines().count() <= 2 {
        if let Some(cap) = STATUS_IN_SHORT_TEXT.captures(trimmed) {
            return Some(SpanErrorSignal::from_result(cap[1].parse::<u16>().ok(), trimmed));
        }
    }

    None
}

/// An XML document whose root element is named for an error: a SOAP `Fault`, with or
/// without its envelope, or a bare `<Error>`, `<ErrorResponse>` or `<Exception>`.
fn inspect_xml_fault(head: &str) -> Option<SpanErrorSignal> {
    static FAULT_ROOT: Lazy<Regex> = Lazy::new(|| {
        Regex::new(r"(?is)^\s*(?:<\?xml[^>]*\?>\s*)?(?:<(?:[\w.-]+:)?Envelope\b[^>]*>\s*(?:<(?:[\w.-]+:)?Header\b[^>]*/>\s*|<(?:[\w.-]+:)?Header\b[^>]*>.*?</(?:[\w.-]+:)?Header>\s*)?<(?:[\w.-]+:)?Body\b[^>]*>\s*)?<(?:[\w.-]+:)?(?:Fault|Error|Errors|ErrorResponse|Exception|ServiceException|Failure)\b[^>]*>")
            .expect("valid regex")
    });
    static FAULT_WORDS: Lazy<Regex> = Lazy::new(|| {
        Regex::new(r"(?is)<(?:[\w.-]+:)?(?:faultstring|faultcode|Message|Reason|Text|Code|Description)\b[^>]*>\s*([^<]{1,200})")
            .expect("valid regex")
    });
    if !head.trim_start().starts_with('<') || !FAULT_ROOT.is_match(head) {
        return None;
    }
    let words: Vec<String> = FAULT_WORDS
        .captures_iter(head)
        .take(3)
        .map(|cap| cap[1].trim().to_string())
        .filter(|w| !w.is_empty())
        .collect();
    let message = if words.is_empty() {
        "the result is an XML fault document".to_string()
    } else {
        format!("XML fault: {}", words.join(": "))
    };
    Some(SpanErrorSignal::from_result(status_code_in_text(&message), message))
}

/// A gRPC status written as text: Go's `rpc error: code = Unavailable desc = …` and
/// Python's `<_InactiveRpcError … status = StatusCode.UNAVAILABLE details = "…">`.
fn inspect_rpc_status_text(text: &str, head: &str) -> Option<SpanErrorSignal> {
    static GO_STYLE: Lazy<Regex> = Lazy::new(|| {
        Regex::new(r"(?i)\brpc error:\s*code\s*=\s*([A-Za-z_]+)(?:\s+desc\s*=\s*([^\r\n]{0,200}))?")
            .expect("valid regex")
    });
    static PYTHON_STYLE: Lazy<Regex> =
        Lazy::new(|| Regex::new(r"\bStatusCode\.([A-Z_]+)\b").expect("valid regex"));
    static DETAILS: Lazy<Regex> = Lazy::new(|| {
        Regex::new(r#"details\s*=\s*"([^"]{0,200})""#).expect("valid regex")
    });

    // A status in a short result is the result. In a long one it is a line of a log.
    let short = text.chars().count() <= 2000 && text.lines().count() <= 25;
    let first_line = text.lines().next().unwrap_or(text);
    let (code, detail) = if let Some(cap) = GO_STYLE.captures(if short { head } else { first_line }) {
        (
            cap[1].to_string(),
            cap.get(2).map(|m| m.as_str().trim().to_string()),
        )
    } else if short && (head.contains("RpcError") || head.contains("status = StatusCode")) {
        let cap = PYTHON_STYLE.captures(head)?;
        (
            cap[1].to_string(),
            DETAILS.captures(head).map(|d| d[1].trim().to_string()),
        )
    } else {
        return None;
    };
    if code.eq_ignore_ascii_case("ok") {
        return None;
    }
    let message = match detail.filter(|d| !d.is_empty()) {
        Some(detail) => format!("gRPC status {code}: {detail}"),
        None => format!("gRPC status {code}"),
    };
    Some(SpanErrorSignal::from_result(None, message))
}

/// Addresses and page names that belong to signing in or proving you are a person.
static SIGN_IN_ADDRESS: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)(?:log[-_]?in|sign[-_]?in|\bsso\b|oauth|/auth\b|authorize|authenticate|accounts\.|/session|captcha|challenge|consent)")
        .expect("valid regex")
});

/// A page that stands in the way of the content: a sign-in form, a bot check or a consent
/// wall. Such a page is short and opens by saying what it is. An article that mentions
/// signing in, or carries a cookie notice, is long and opens with its own title.
fn inspect_wall_page(text: &str) -> Option<SpanErrorSignal> {
    static TITLE: Lazy<Regex> =
        Lazy::new(|| Regex::new(r"(?is)<(?:title|h1)[^>]*>\s*([^<]{1,160})").expect("valid regex"));
    static OPENS_AS_A_WALL: Lazy<Regex> = Lazy::new(|| {
        Regex::new(r"(?ix)^(?:please\s+)?(?:
              sign\s*in | log\s*in | login | signin | just\s+a\s+moment | attention\s+required
            | are\s+you\s+a\s+robot | are\s+you\s+(?:a\s+)?human | verify\s+(?:that\s+)?you(?:'re|\s+are)\s+(?:a\s+)?human
            | verifying\s+you\s+are\s+human | security\s+check | captcha | robot\s+check | before\s+you\s+continue
            | checking\s+your\s+browser | one\s+more\s+step | pardon\s+our\s+interruption | human\s+verification
            | unusual\s+traffic | bot\s+(?:check|verification) | authentication\s+required | we\s+value\s+your\s+privacy
            | cookie\s+consent | consent\s+required | your\s+privacy\s+choices
            )(?:\s*$|\s*[-|·:!….,—–(]|\s+(?:to|with|required|page|form|here|or|using|your)\b)")
            .expect("valid regex")
    });
    static WALL_SIGNS: Lazy<Vec<Regex>> = Lazy::new(|| {
        [
            r#"(?i)type\s*=\s*["']?password"#,
            r"(?i)forgot\s+(?:your\s+)?password",
            r"(?i)\bremember\s+me\b",
            r"(?i)captcha|cf-chl|challenge-platform|turnstile",
            r"(?i)enable\s+(?:javascript|cookies)",
            r"(?i)verify\s+(?:that\s+)?you(?:'re|\s+are)\s+(?:a\s+)?human|not\s+a\s+robot",
            r"(?i)checking\s+your\s+browser",
            r"(?i)\b(?:accept|reject)\s+all\b",
            r"(?i)\bcontinue\s+with\s+(?:google|microsoft|apple|github|sso|email)\b",
            r"(?i)\bpassword\b",
        ]
        .iter()
        .map(|p| Regex::new(p).expect("valid regex"))
        .collect()
    });

    let head: String = text.chars().take(8000).collect();
    let visible = if head.contains('<') {
        strip_tags(&head).chars().count()
    } else {
        head.chars().count()
    };
    if text.chars().count() > 8000 || visible > 6000 {
        return None;
    }
    let opening = TITLE
        .captures(&head)
        .map(|cap| cap[1].trim().to_string())
        .or_else(|| {
            head.lines()
                .map(|l| l.trim().trim_start_matches(['#', '*', '>', '=', '-']).trim())
                .find(|l| !l.is_empty())
                .map(|l| l.trim_end_matches(['#', '*']).trim().to_string())
        })
        .unwrap_or_default();
    let opens_as_a_wall = OPENS_AS_A_WALL.is_match(&opening);
    let signs = WALL_SIGNS.iter().filter(|re| re.is_match(&head)).count();
    let is_wall = (opens_as_a_wall && (visible <= 1500 || signs >= 1)) || (visible <= 800 && signs >= 3);
    if !is_wall {
        return None;
    }
    let named: String = opening.chars().take(80).collect();
    Some(SpanErrorSignal::not_the_data(if named.is_empty() {
        "the page that came back is a sign-in page or a bot check, not the content asked for".to_string()
    } else {
        format!("the page that came back is a sign-in page or a bot check, not the content asked for: {named}")
    }))
}

/// A redirect to a sign-in page with nothing in the body: where the request was sent on to.
fn sign_in_redirect(obj: &Map<String, Value>) -> Option<String> {
    let redirect_status = ["status", "status_code", "statusCode", "code", "http_status"]
        .iter()
        .filter_map(|k| obj.get(*k).filter(|v| v.is_number()).and_then(value_as_u64))
        .any(|code| (300..=399).contains(&code));
    let redirected = obj.get("redirected") == Some(&Value::Bool(true));
    if !redirect_status && !redirected {
        return None;
    }
    let mut targets: Vec<&str> = Vec::new();
    if let Some(Value::Object(headers)) = obj.get("headers") {
        for (name, value) in headers {
            if name.eq_ignore_ascii_case("location") {
                targets.extend(value.as_str());
            }
        }
    }
    for key in ["location", "Location", "redirect_url", "redirectUrl", "redirected_to", "redirect", "final_url", "finalUrl"] {
        targets.extend(obj.get(key).and_then(Value::as_str));
    }
    if redirected {
        targets.extend(obj.get("url").and_then(Value::as_str));
    }
    let target = targets.into_iter().find(|t| SIGN_IN_ADDRESS.is_match(t))?;
    let has_body = ["body", "content", "text", "result", "html", "data", "markdown"].iter().any(|k| match obj.get(*k) {
        Some(Value::String(s)) => !s.trim().is_empty(),
        Some(Value::Array(items)) => !items.is_empty(),
        Some(Value::Object(inner)) => !inner.is_empty(),
        _ => false,
    });
    (!has_body).then(|| target.chars().take(120).collect())
}

fn input_strings(value: &Value, depth: usize, out: &mut Vec<(String, String)>, key: &str) {
    if depth > 4 {
        return;
    }
    match value {
        Value::String(s) => out.push((key.to_ascii_lowercase(), s.trim().to_string())),
        Value::Array(items) => items.iter().for_each(|v| input_strings(v, depth + 1, out, key)),
        Value::Object(map) => map.iter().for_each(|(k, v)| input_strings(v, depth + 1, out, k)),
        _ => {}
    }
}

/// True when the call asked for something at an address: a URL, a link or a domain.
fn names_an_address(span: &Span) -> bool {
    if ["url.full", "http.url"].iter().any(|k| span.attributes.contains_key(*k)) {
        return true;
    }
    let mut strings = Vec::new();
    if let Some(input) = &span.input {
        input_strings(input, 0, &mut strings, "");
    }
    strings.iter().any(|(key, value)| {
        let lower = value.to_ascii_lowercase();
        lower.starts_with("http://")
            || lower.starts_with("https://")
            || matches!(key.as_str(), "url" | "uri" | "href" | "link" | "address" | "domain" | "site" | "page_url")
    })
}

/// True when the call itself asked for a sign-in page, so getting one is the right answer.
fn asks_for_a_sign_in_page(span: &Span) -> bool {
    let mut strings = Vec::new();
    if let Some(input) = &span.input {
        input_strings(input, 0, &mut strings, "");
    }
    for key in ["url.full", "http.url"] {
        if let Some(Value::String(url)) = span.attributes.get(key) {
            strings.push((String::new(), url.clone()));
        }
    }
    strings.iter().any(|(_, value)| SIGN_IN_ADDRESS.is_match(value))
}

/// Words in a tool's name that say it changes something, one item or many.
const ACTION_VERBS: &[&str] = &[
    "create", "update", "import", "send", "write", "insert", "upsert", "bulk", "batch", "sync",
    "upload", "post", "delete", "remove", "add", "apply", "publish", "push", "move", "assign",
    "transition", "set", "save", "submit", "notify", "invite", "edit", "modify", "patch", "put",
    "merge", "close", "archive", "tag", "label", "enqueue", "schedule", "migrate", "copy",
    "ingest", "index", "append", "email", "mail", "translate", "convert", "deploy", "refund",
    "charge", "pay", "book", "register", "enrich", "export", "load",
];

/// Words in a tool's name that say its result is a report on something else. Failures in
/// such a result are what was asked about, not a problem with the call.
const REPORT_WORDS: &[&str] = &[
    "test", "tests", "lint", "check", "checks", "ci", "report", "reports", "status", "validate",
    "verify", "analyze", "analyse", "scan", "audit", "get", "list", "search", "query", "fetch",
    "read", "find", "count", "logs", "log", "errors", "issues", "history", "stats",
];

fn counter_name(key: &str) -> String {
    key.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect::<String>()
        .to_ascii_lowercase()
}

static NOT_DONE_COUNTER: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"^(?:num|number|n|count|total|rows?|records?|items?)?(?:of)?(failed|failures?|rejected|skipped|errored|errors?|invalid|dropped|unprocessed|notwritten|notprocessed|notimported|notsent|bounced|declined|unsuccessful)(?:count|rows|records|items|total|num|ids)?$")
        .expect("valid regex")
});
static DONE_COUNTER: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"^(?:num|number|n|count|total|rows?|records?|items?)?(?:of)?(succeeded|success|successful|successes|ok|accepted|written|created|updated|inserted|imported|processed|sent|delivered|saved|synced|applied|deleted|completed|modified|upserted|uploaded|translated|enriched)(?:count|rows|records|items|total|num|ids)?$")
        .expect("valid regex")
});
static ASKED_COUNTER: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"^(?:num|number|n|count|total|rows?|records?|items?)?(?:of)?(requested|attempted|submitted|received|expected|input|total)(?:count|rows|records|items|num)?$")
        .expect("valid regex")
});

#[derive(Default)]
struct Tally {
    not_done: Option<u64>,
    done: Option<u64>,
    asked: Option<u64>,
    what: Option<String>,
}

impl Tally {
    fn read(&mut self, map: &Map<String, Value>) {
        for (key, value) in map {
            let amount = match value {
                Value::Number(_) => value_as_u64(value),
                Value::Array(items) => Some(items.len() as u64),
                _ => None,
            };
            let Some(amount) = amount else { continue };
            let name = counter_name(key);
            if NOT_DONE_COUNTER.is_match(&name) {
                if amount > 0 && self.not_done.map(|n| amount > n).unwrap_or(true) {
                    self.not_done = Some(amount);
                    self.what = Some(key.clone());
                }
            } else if DONE_COUNTER.is_match(&name) {
                self.done = Some(self.done.unwrap_or(0).max(amount));
            } else if value.is_number() && ASKED_COUNTER.is_match(&name) {
                self.asked = Some(self.asked.unwrap_or(0).max(amount));
            }
        }
    }

    fn shortfall(&self) -> Option<(u64, String)> {
        if let (Some(not_done), Some(what)) = (self.not_done, &self.what) {
            return Some((not_done, format!("{not_done} under \"{what}\"")));
        }
        match (self.done, self.asked) {
            (Some(done), Some(asked)) if done < asked => {
                Some((asked - done, format!("{done} done of {asked} asked for")))
            }
            _ => None,
        }
    }
}

/// A result that worked and itself says some items did not: `{"updated": 18, "failed": 2}`,
/// a non-empty `errors` list beside the successes, `written` below `requested`, or the
/// same in words ("47 accepted, 3 rejected"). Only for tools that change something: in a
/// test run or an error report, failures are the answer.
fn inspect_shortfall(span: &Span) -> Option<SpanErrorSignal> {
    static COUNTED_NOT_DONE: Lazy<Regex> = Lazy::new(|| {
        Regex::new(r"(?i)\b(\d[\d,]*)\s+(?:\w+\s+){0,2}?(?:failed|rejected|skipped|errors?|errored|invalid|dropped|bounced|unsuccessful|not\s+(?:written|imported|processed|sent|created|updated))\b")
            .expect("valid regex")
    });
    static COUNTED_DONE: Lazy<Regex> = Lazy::new(|| {
        Regex::new(r"(?i)\b(\d[\d,]*)\s+(?:\w+\s+){0,2}?(?:accepted|succeeded|successful|ok|written|imported|created|updated|inserted|sent|delivered|processed|saved|synced|uploaded|applied)\b")
            .expect("valid regex")
    });
    static DONE_OF_ASKED: Lazy<Regex> = Lazy::new(|| {
        Regex::new(r"(?i)\b(\d[\d,]*)\s+(?:of|out\s+of|/)\s+(\d[\d,]*)\s+(?:\w+\s+){0,2}?(?:written|imported|created|updated|inserted|sent|delivered|processed|saved|synced|succeeded|accepted|uploaded|applied)\b")
            .expect("valid regex")
    });

    if !matches!(span.kind, SpanKind::Tool | SpanKind::Http) {
        return None;
    }
    let words = split_identifier(&display_tool_name(span));
    let method_changes = span
        .input
        .as_ref()
        .and_then(|i| i.get("method"))
        .and_then(Value::as_str)
        .map(|m| matches!(m.to_ascii_uppercase().as_str(), "POST" | "PUT" | "PATCH" | "DELETE"))
        .unwrap_or(false);
    let acts = method_changes || words.iter().any(|w| ACTION_VERBS.contains(&w.as_str()));
    let reports = words.iter().any(|w| REPORT_WORDS.contains(&w.as_str()));
    if !acts || reports {
        return None;
    }
    let view = open_tool_result(span.output.as_ref()?);

    let mut tally = Tally::default();
    for value in &view.structured {
        if let Value::Object(map) = value.as_ref() {
            tally.read(map);
            for wrapper in ["summary", "result", "results", "stats", "data", "meta", "response", "counts", "totals"] {
                if let Some(Value::Object(inner)) = map.get(wrapper) {
                    tally.read(inner);
                }
            }
        }
    }
    let number = |raw: &str| raw.replace(',', "").parse::<u64>().ok();
    let mut found = tally.shortfall().map(|(n, said)| (Some(n), tally.done, said));
    if found.is_none() {
        for text in view.texts.iter().filter(|t| t.chars().count() <= 600) {
            let not_done = COUNTED_NOT_DONE
                .captures_iter(text)
                .filter_map(|cap| number(&cap[1]))
                .find(|n| *n > 0);
            let done = COUNTED_DONE.captures(text).and_then(|cap| number(&cap[1]));
            if let (Some(not_done), Some(done)) = (not_done, done) {
                found = Some((Some(not_done), Some(done), text.trim().chars().take(160).collect()));
                break;
            }
            if let Some(cap) = DONE_OF_ASKED.captures(text) {
                if let (Some(done), Some(asked)) = (number(&cap[1]), number(&cap[2])) {
                    if done < asked {
                        found = Some((Some(asked - done), Some(done), text.trim().chars().take(160).collect()));
                        break;
                    }
                }
            }
        }
    }
    let (not_done, done, said) = found?;
    Some(SpanErrorSignal {
        http_status: None,
        message: format!("the result says some items were not done: {said}"),
        is_timeout_or_rpc: false,
        kind: ProblemKind::Shortfall { not_done, done },
    })
}

fn strip_tags(html: &str) -> String {
    static TAG: Lazy<Regex> = Lazy::new(|| Regex::new(r"<[^>]*>").expect("valid regex"));
    TAG.replace_all(html, " ").split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Phrases an API uses in a `message` field when the whole body is an error.
static API_ERROR_PHRASE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(&format!(
        r"(?i)\b(?:rate\s+limit|too\s+many\s+requests|quota\s+exceeded|throttl\w*|{HTTP_REASONS}|bad\s+credentials|invalid\s+(?:api\s+key|token|credentials|grant)|not\s+authorized|not\s+authenticated|authentication\s+(?:failed|required)|(?:credentials|api\s+key|token)\s+(?:were|was|is|are)\s+(?:not\s+provided|missing|invalid|required)|access\s+denied|permission\s+denied|timed\s+out|timeout|upstream|connection\s+(?:refused|reset|error)|temporarily\s+unavailable|try\s+again\s+later|server\s+error|expired\s+token|token\s+expired)\b"
    ))
    .expect("valid regex")
});

/// The gRPC status names other than `OK`, in the order of their numbers from 1.
const RPC_STATUS_NAMES: [&str; 16] = [
    "CANCELLED",
    "UNKNOWN",
    "INVALID_ARGUMENT",
    "DEADLINE_EXCEEDED",
    "NOT_FOUND",
    "ALREADY_EXISTS",
    "PERMISSION_DENIED",
    "RESOURCE_EXHAUSTED",
    "FAILED_PRECONDITION",
    "ABORTED",
    "OUT_OF_RANGE",
    "UNIMPLEMENTED",
    "INTERNAL",
    "UNAVAILABLE",
    "DATA_LOSS",
    "UNAUTHENTICATED",
];

/// Operating-system error names: `ECONNREFUSED`, `ETIMEDOUT`, `ENOTFOUND`, `EAI_AGAIN`.
static SYSTEM_ERROR_CODE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^E(?:AI_)?[A-Z]{3,}$").expect("valid regex"));

/// Field names that hold an error and nothing else: `errorMessage`, `error_description`,
/// `faultstring`, `exception`, `errorSummary`. Plain `error` and `errors` have their own
/// rules, because a list under `errors` can also be the data an error tracker returns.
static ERROR_FIELD_NAME: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"^(?:error|err|fault|exception)(?:message|messages|msg|description|detail|details|string|summary|text|reason)$|^(?:fault|exception)$")
        .expect("valid regex")
});

/// The text of an error when the object describes an error and carries no data.
///
/// One field must be named for an error and hold words (or, for `errors`, a map of
/// field name to complaint). Everything beside it must be a plain value or empty, so an
/// object that also returns rows or a record is left to the other checks.
fn error_description_only(obj: &Map<String, Value>) -> Option<String> {
    fn words(value: &Value) -> Option<String> {
        match value {
            Value::String(text) => {
                let text = text.trim();
                let says_nothing = text.is_empty()
                    || ["0", "none", "null", "ok", "success", "false"]
                        .iter()
                        .any(|w| text.eq_ignore_ascii_case(w));
                (!says_nothing).then(|| text.chars().take(300).collect())
            }
            Value::Array(items) if !items.is_empty() => {
                items.iter().all(Value::is_string).then(|| {
                    items.iter().filter_map(Value::as_str).collect::<Vec<_>>().join("; ")
                })
            }
            Value::Object(inner) if !inner.is_empty() => inner
                .values()
                .find_map(words)
                .or_else(|| Some(Value::Object(inner.clone()).to_string())),
            _ => None,
        }
    }

    let mut described = None;
    for (key, value) in obj {
        let name: String = key
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .collect::<String>()
            .to_ascii_lowercase();
        let names_an_error = ERROR_FIELD_NAME.is_match(&name);
        let complaints_by_field = name == "errors" && value.is_object();
        if names_an_error || complaints_by_field {
            if let Some(text) = words(value) {
                described.get_or_insert(text);
                continue;
            }
        }
        let carries_data = match value {
            Value::Array(items) => !items.is_empty(),
            Value::Object(inner) => !inner.is_empty(),
            _ => false,
        };
        if carries_data {
            return None;
        }
    }
    described
}

/// Phrases in a tool's own `warning` that say its result cannot be relied on.
static DEGRADED_WARNING: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)\b(?:unavailable|degraded|timed\s+out|timeout|incomplete|partial(?:ly)?|truncated|stale|fall(?:ing|en)?\s*back|fallback|could\s+not|unable\s+to|failed|failure|error|unreachable|skipped|not\s+reachable|returning\s+empty)\b")
        .expect("valid regex")
});

fn first_string<'a>(obj: &'a Map<String, Value>, keys: &[&str]) -> Option<&'a str> {
    keys.iter().find_map(|key| match obj.get(*key) {
        Some(Value::String(s)) if !s.trim().is_empty() => Some(s.trim()),
        _ => None,
    })
}

fn inspect_structured_error(obj: &Map<String, Value>) -> Option<SpanErrorSignal> {
    let mut detected = false;
    let mut http_status: Option<u16> = None;
    let mut message: Option<String> = None;
    let mut is_timeout_or_rpc = obj.contains_key("jsonrpc");

    if let Some(err_val) = obj.get("error") {
        match err_val {
            Value::Null | Value::Bool(false) => {}
            Value::Bool(true) => {
                detected = true;
            }
            Value::String(s) => {
                let trimmed = s.trim();
                if !trimmed.is_empty() && !trimmed.eq_ignore_ascii_case("none") {
                    detected = true;
                    message = Some(trimmed.to_string());
                }
            }
            Value::Object(err_obj) if !err_obj.is_empty() => {
                detected = true;
                if let Some(Value::String(msg)) = err_obj.get("message") {
                    if !msg.trim().is_empty() {
                        message = Some(msg.trim().to_string());
                    }
                }
                if message.is_none() {
                    message = Some(Value::Object(err_obj.clone()).to_string());
                }
                if let Some(code) = ["code", "status", "status_code", "statusCode"]
                    .iter()
                    .find_map(|k| err_obj.get(*k).and_then(value_as_u64))
                    .filter(|c| (400..=599).contains(c))
                {
                    http_status = u16::try_from(code).ok();
                }
            }
            Value::Array(arr) if !arr.is_empty() => {
                detected = true;
                message = Some(Value::Array(arr.clone()).to_string());
            }
            Value::Number(n) if n.as_i64() != Some(0) && n.as_u64() != Some(0) => {
                detected = true;
                message = Some(format!("error code {n}"));
            }
            _ => {}
        }
    }

    // AWS-style `{"Error": {"Code": "…", "Message": "…"}}`.
    if let Some(Value::Object(err_obj)) = obj.get("Error") {
        if err_obj.contains_key("Code") || err_obj.contains_key("Message") {
            detected = true;
            if message.is_none() {
                message = first_string(err_obj, &["Message", "Code"]).map(str::to_string);
            }
        }
    }

    // A command run somewhere else for the agent: it ended with a non-zero exit code, wrote
    // to its error stream, and printed nothing. A command that printed output and then
    // exited non-zero is left alone, since many do that with nothing wrong.
    if !detected {
        let exit_code = ["exit_code", "exitCode", "exit_status", "returncode", "return_code"]
            .iter()
            .find_map(|k| obj.get(*k).and_then(Value::as_i64));
        let text_of = |key: &str| obj.get(key).and_then(Value::as_str).map(str::trim).unwrap_or("");
        if exit_code.is_some_and(|c| c != 0) && !text_of("stderr").is_empty() && text_of("stdout").is_empty() {
            detected = true;
            message = Some(text_of("stderr").chars().take(512).collect());
        }
    }

    // GraphQL: `{"data": null, "errors": [{"message": "…"}]}`.
    if let Some(Value::Array(errors)) = obj.get("errors") {
        let graphql_shaped = !errors.is_empty()
            && errors
                .iter()
                .all(|e| e.get("message").map(Value::is_string).unwrap_or(false))
            && (obj.contains_key("data")
                || errors.iter().any(|e| {
                    e.get("extensions").is_some() || e.get("locations").is_some() || e.get("path").is_some()
                }));
        if graphql_shaped {
            detected = true;
            if message.is_none() {
                message = errors
                    .first()
                    .and_then(|e| e.get("message"))
                    .and_then(Value::as_str)
                    .map(str::to_string);
            }
        }
    }

    for flag in ["isError", "is_error"] {
        if obj.get(flag) == Some(&Value::Bool(true)) {
            detected = true;
        }
    }
    if obj.get("ok") == Some(&Value::Bool(false)) {
        detected = true;
    }
    if obj.get("success") == Some(&Value::Bool(false)) {
        detected = true;
    }
    if obj.get("timed_out") == Some(&Value::Bool(true))
        || obj.get("timeout") == Some(&Value::Bool(true))
    {
        detected = true;
        is_timeout_or_rpc = true;
        if message.is_none() {
            message = Some("operation timed out".to_string());
        }
    }

    if let Some(Value::String(st)) = obj.get("status") {
        let lower = st.trim().to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "error" | "failed" | "timeout" | "timed_out" | "rate_limited"
        ) {
            detected = true;
            if lower.starts_with("time") {
                is_timeout_or_rpc = true;
            }
            if message.is_none() {
                message = Some(format!("status: {lower}"));
            }
        }
    }

    for status_key in [
        "status_code",
        "statusCode",
        "http_status",
        "httpStatus",
        "httpStatusCode",
        "http_status_code",
        "response_code",
        "responseCode",
        "status",
    ] {
        // A numeric status only: "status": "404" as text is handled above as a word.
        let Some(code_u64) = obj.get(status_key).and_then(|v| match v {
            Value::Number(_) => value_as_u64(v),
            Value::String(_) if status_key != "status" => value_as_u64(v),
            _ => None,
        }) else {
            continue;
        };
        if (400..=599).contains(&code_u64) {
            detected = true;
            if let Ok(code) = u16::try_from(code_u64) {
                http_status = Some(code);
                if matches!(code, 408 | 504) {
                    is_timeout_or_rpc = true;
                }
            }
        }
    }

    // `{"code": 502, "codeText": "Bad Gateway"}` or `{"code": 429, "message": "…"}`.
    if let Some(code_u64) = obj.get("code").filter(|v| v.is_number()).and_then(value_as_u64) {
        if (400..=599).contains(&code_u64)
            && (obj.contains_key("codeText")
                || obj.get("message").map(Value::is_string).unwrap_or(false))
        {
            detected = true;
            http_status = http_status.or(u16::try_from(code_u64).ok());
        }
    }

    // A gRPC status as an object: `{"code": "UNAVAILABLE", "message": "…"}`, or the
    // number with its `details`: `{"code": 14, "message": "…", "details": []}`.
    if !detected && obj.get("message").map(Value::is_string).unwrap_or(false) {
        let carries_data = obj.iter().any(|(k, v)| {
            !matches!(k.as_str(), "details" | "metadata" | "trailers")
                && match v {
                    Value::Array(items) => !items.is_empty(),
                    Value::Object(inner) => !inner.is_empty(),
                    _ => false,
                }
        });
        let named = obj
            .get("code")
            .and_then(Value::as_str)
            .map(|c| c.trim().trim_start_matches("StatusCode.").replace(['-', ' '], "_").to_ascii_uppercase())
            .filter(|c| RPC_STATUS_NAMES.contains(&c.as_str()));
        let numbered = obj
            .get("code")
            .filter(|v| v.is_number())
            .and_then(value_as_u64)
            .filter(|c| (1..=16).contains(c) && obj.contains_key("details"));
        if !carries_data {
            if let Some(name) = named {
                detected = true;
                let said = first_string(obj, &["message"]).unwrap_or_default();
                message = Some(format!("gRPC status {name}: {said}"));
            } else if let Some(code) = numbered {
                detected = true;
                let name = RPC_STATUS_NAMES[(code - 1) as usize];
                let said = first_string(obj, &["message"]).unwrap_or_default();
                message = Some(format!("gRPC status {name}: {said}"));
            }
        }
    }

    // A redirect to a sign-in page, with nothing in the body.
    if !detected {
        if let Some(target) = sign_in_redirect(obj) {
            return Some(SpanErrorSignal::not_the_data(format!(
                "the request was sent on to a sign-in page and no content came back: {target}"
            )));
        }
    }

    // Serverless function errors: `{"errorMessage": "…", "errorType": "…"}`.
    if let Some(msg) = first_string(obj, &["errorMessage", "error_message"]) {
        if obj.contains_key("errorType")
            || obj.contains_key("error_type")
            || obj.contains_key("stackTrace")
            || obj.contains_key("error_code")
        {
            detected = true;
            message.get_or_insert_with(|| msg.to_string());
        }
    }
    if let Some(kind) = first_string(obj, &["__type", "exception", "exceptionType", "exception_type"]) {
        if kind.ends_with("Exception") || kind.ends_with("Error") || obj.contains_key("exception") {
            detected = true;
            message.get_or_insert_with(|| kind.to_string());
        }
    }
    if first_string(obj, &["traceback", "stack_trace", "stackTrace", "stacktrace"]).is_some() {
        detected = true;
    }

    // An operating-system error passed straight through:
    // `{"code": "ECONNREFUSED", "errno": -61, "syscall": "connect"}`.
    let errno_set = obj
        .get("errno")
        .and_then(Value::as_i64)
        .map(|n| n != 0)
        .unwrap_or(false);
    let system_code = first_string(obj, &["code", "errno"]).filter(|c| SYSTEM_ERROR_CODE.is_match(c));
    if errno_set || system_code.is_some() {
        detected = true;
        if let Some(code) = system_code {
            message.get_or_insert_with(|| code.to_string());
        }
    }

    // A result that is an error description and nothing else: `{"errorMessage": "…"}`,
    // `{"fault": {"faultstring": "…"}}`, `{"errorMessages": ["…"], "errors": {}}`.
    if !detected {
        if let Some(described) = error_description_only(obj) {
            detected = true;
            message = Some(described);
        }
    }

    // A body that is nothing but a message, and the message reports a failure:
    // `{"message": "API rate limit exceeded…", "documentation_url": "…"}`.
    if !detected {
        if let Some(msg) = first_string(obj, &["message", "detail", "error_description", "msg", "Message"]) {
            let only_scalars = obj.values().all(|v| !v.is_array() && !v.is_object());
            let small = obj.len() <= 6;
            let has_docs_link = obj.contains_key("documentation_url") || obj.contains_key("documentationUrl");
            if only_scalars && small && API_ERROR_PHRASE.is_match(msg) && (has_docs_link || msg.len() <= 240) {
                detected = true;
                message = Some(msg.to_string());
            }
        }
    }

    // Text fields that hold a raw response: an HTML error page, a status line, an error message.
    if !detected {
        for key in ["result", "body", "content", "text", "output", "response", "html", "data", "markdown", "page_content"] {
            if let Some(Value::String(text)) = obj.get(key) {
                if let Some(signal) = inspect_error_text(text) {
                    return Some(signal);
                }
            }
        }
    }

    // The tool itself warns that what it returned cannot be relied on, and returned nothing.
    if !detected {
        let warning = first_string(obj, &["warning", "warn"]).map(str::to_string).or_else(|| {
            match obj.get("warnings") {
                Some(Value::Array(items)) => items
                    .iter()
                    .filter_map(Value::as_str)
                    .find(|s| DEGRADED_WARNING.is_match(s))
                    .map(str::to_string),
                _ => None,
            }
        });
        if let Some(warning) = warning {
            let returned_nothing = fm_core::dominant_array(&Value::Object(obj.clone()))
                .map(|items| items.is_empty())
                .unwrap_or(false);
            if returned_nothing && DEGRADED_WARNING.is_match(&warning) {
                detected = true;
                message = Some(format!("the tool returned nothing and warned: {warning}"));
            }
        }
    }

    if !detected {
        return None;
    }

    if message.is_none() {
        for key in ["error_message", "errorMessage", "message", "detail", "reason", "codeText", "body"] {
            if let Some(Value::String(s)) = obj.get(key) {
                let trimmed = s.trim();
                if !trimmed.is_empty() {
                    message = Some(trimmed.chars().take(300).collect());
                    break;
                }
            }
        }
    }

    let final_message = message.unwrap_or_else(|| {
        if let Some(code) = http_status {
            format!("HTTP status {code}")
        } else {
            "structured error in tool output".to_string()
        }
    });

    if mentions_timeout_or_rpc(&final_message) {
        is_timeout_or_rpc = true;
    }

    Some(SpanErrorSignal {
        http_status,
        message: final_message,
        is_timeout_or_rpc,
        kind: ProblemKind::Failed,
    })
}

fn mentions_timeout_or_rpc(s: &str) -> bool {
    let lower = s.to_ascii_lowercase();
    lower.contains("timeout")
        || lower.contains("timed out")
        || lower.contains("timed_out")
        || lower.contains("deadline")
        || lower.contains("jsonrpc")
        || lower.contains("json-rpc")
        || lower.contains("eth_")
        || lower
            .split(|c: char| !c.is_ascii_alphanumeric())
            .any(|tok| tok == "rpc")
}

pub(crate) fn is_inspectable_span(span: &Span) -> bool {
    if is_local_workspace_tool(span) {
        return false;
    }
    matches!(span.kind, SpanKind::Tool | SpanKind::Http | SpanKind::Llm)
        || span.parent_id.is_some()
}

/// Arguments that change from one attempt to the next without changing what is asked for.
const VOLATILE_ARGUMENT_KEYS: &[&str] = &[
    "retry",
    "retries",
    "attempt",
    "attempts",
    "retry_count",
    "timeout",
    "timeout_ms",
    "timeout_seconds",
    "request_id",
    "requestid",
    "idempotency_key",
    "idempotencykey",
    "trace_id",
    "traceid",
    "nonce",
    "timestamp",
    "ts",
    "_ts",
];

fn material_arguments(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut kept = Map::new();
            for (key, val) in map {
                if VOLATILE_ARGUMENT_KEYS.contains(&key.to_ascii_lowercase().as_str()) {
                    continue;
                }
                kept.insert(key.clone(), material_arguments(val));
            }
            Value::Object(kept)
        }
        Value::Array(items) => Value::Array(items.iter().map(material_arguments).collect()),
        Value::String(s) => {
            let trimmed = s.trim();
            // Arguments given as a JSON string compare equal to the same arguments as an object.
            if trimmed.starts_with('{') || trimmed.starts_with('[') {
                if let Ok(parsed) = serde_json::from_str::<Value>(trimmed) {
                    return material_arguments(&parsed);
                }
            }
            Value::String(trimmed.to_string())
        }
        other => other.clone(),
    }
}

/// What a call asked for, for telling a retry from a different call to the same tool.
fn call_arguments(span: &Span) -> Option<Value> {
    if let Some(input) = span.input.as_ref().filter(|v| !v.is_null()) {
        return Some(material_arguments(input));
    }
    for key in ["url.full", "http.url", "url.path", "http.target"] {
        if let Some(Value::String(url)) = span.attributes.get(key) {
            return Some(Value::String(url.trim().to_string()));
        }
    }
    None
}

/// True when `later` is the same call as `earlier`: the same tool asked for the same thing.
/// When neither call recorded its arguments there is only the tool name to go on.
pub(crate) fn is_same_call(earlier: &Span, later: &Span) -> bool {
    if normalized_tool_name(earlier) != normalized_tool_name(later) {
        return false;
    }
    call_arguments(earlier) == call_arguments(later)
}

const LIST_VERBS: &[&str] = &[
    "list", "search", "query", "all", "export", "report", "count", "sync", "scan", "find",
    "browse", "aggregate", "range",
];

const CREATE_VERBS: &[&str] = &[
    "create", "put", "add", "insert", "register", "upload", "write", "post", "new", "make",
    "upsert", "save", "store", "invite", "provision", "open", "init", "initialize", "set",
];

/// A lookup that came back "not there", which the agent then dealt with: it said the thing
/// does not exist, or it went on to create it. That is an answer, not a hidden failure.
fn is_handled_absence(
    span: &Span,
    signal: &SpanErrorSignal,
    later_spans: &[&Span],
    closing: &Closing,
) -> bool {
    if signal.class() != ErrorClass::NotFound {
        return false;
    }
    let words = split_identifier(&display_tool_name(span));
    if words.iter().any(|w| LIST_VERBS.contains(&w.as_str())) {
        return false;
    }
    let created_afterwards = later_spans.iter().any(|later| {
        !is_local_workspace_tool(later)
            && !span_has_error_signal(later)
            && split_identifier(&display_tool_name(later))
                .iter()
                .any(|w| CREATE_VERBS.contains(&w.as_str()))
    });
    created_afterwards || closing.states_absence()
}

/// Detect unrecovered, undisclosed swallowed tool errors when `run.status == RunStatus::Ok`.
pub(crate) fn detect_swallowed_tool_errors(
    run: &RedactedRun,
    contract: Option<&MissionContract>,
    observed_output_count: Option<u64>,
) -> Vec<Finding> {
    if run.status != RunStatus::Ok {
        return Vec::new();
    }

    // One wrapped tool call is not an agent that finished and hid the error.
    if is_mcp_tool_observation(run) {
        return Vec::new();
    }

    let closing = Closing::of_run(run);
    let ordered = chronological_span_indices(&run.spans);
    let tools_with_unexhausted_pagination = unexhausted_tools(run);

    let mut unrecovered: Vec<(&Span, SpanErrorSignal)> = Vec::new();

    for (pos, &idx) in ordered.iter().enumerate() {
        let span = &run.spans[idx];
        if !is_inspectable_span(span) {
            continue;
        }
        let Some(signal) = extract_span_error_signal(span) else {
            continue;
        };

        let tool_norm = normalized_tool_name(span);

        // Determine if this errored span was a pagination continuation (page 2+) attempt.
        let earlier_paginated_on_same_tool = ordered[..pos].iter().any(|&prev_idx| {
            let prev = &run.spans[prev_idx];
            normalized_tool_name(prev) == tool_norm
                && !span_has_error_signal(prev)
                && span_has_unexhausted_pagination(prev)
        });
        let is_pagination_continuation_error =
            has_continuation_params(span) || earlier_paginated_on_same_tool;

        // A retry recovers a failure only when it is the same call succeeding later:
        // the same tool asked for the same thing. Another call to that tool with other
        // arguments says nothing about the one that failed.
        let recovered = ordered[(pos + 1)..].iter().any(|&later_idx| {
            let later = &run.spans[later_idx];
            if !is_inspectable_span(later) || normalized_tool_name(later) != tool_norm {
                return false;
            }
            if span_has_error_signal(later) {
                return false;
            }
            // If pagination on this tool ultimately failed / remained unexhausted, do not treat
            // a clean earlier or partial span as full recovery.
            if tools_with_unexhausted_pagination.contains(&tool_norm) {
                return false;
            }
            if is_pagination_continuation_error {
                // A failed later page is recovered by any later page that came through.
                return has_continuation_params(later);
            }
            is_same_call(span, later)
        });
        if recovered {
            continue;
        }

        let later_spans: Vec<&Span> = ordered[(pos + 1)..].iter().map(|&i| &run.spans[i]).collect();
        if is_handled_absence(span, &signal, &later_spans, &closing) {
            continue;
        }

        unrecovered.push((span, signal));
    }

    let refs: Vec<FailureRef> = unrecovered
        .iter()
        .map(|(span, sig)| FailureRef::for_span(span, sig.http_status, &sig.message, sig.class()))
        .collect();

    // With no closing message captured there is no telling whether the agent told the
    // user. The run still reported success over a failed call, so it is flagged as before,
    // and the finding says plainly what could not be checked.
    let closing_unseen = !closing_message_captured(run);

    // A failed command in the agent's own workspace is not counted here, but an admission
    // in the closing message may be about it.
    let workspace_tool_failed = run.spans.iter().any(|s| {
        is_local_workspace_tool(s) && (s.status == SpanStatus::Error || s.error.is_some())
    });

    let mut undisclosed: Vec<(&Span, SpanErrorSignal)> = Vec::new();
    let mut unclear: Vec<(&Span, SpanErrorSignal, String)> = Vec::new();
    let mut disclosed_count = 0usize;
    for (i, (span, signal)) in unrecovered.iter().enumerate() {
        let others: Vec<&FailureRef> = refs
            .iter()
            .enumerate()
            .filter(|(j, _)| *j != i)
            .map(|(_, r)| r)
            .collect();
        let later = later_working_calls(run, span);
        let told = match signal.kind {
            ProblemKind::Shortfall { not_done, done } => {
                closing.disclosure_of_shortfall(&refs[i], not_done, done)
            }
            _ => closing.disclosure_of(
                &refs[i],
                &others,
                &stand_in_tools(span, &later),
                others.is_empty() && !workspace_tool_failed,
            ),
        };
        let tool = plain_tool_name(span);
        match told {
            Disclosure::Told => disclosed_count += 1,
            _ if closing_unseen => undisclosed.push((span, signal.clone())),
            Disclosure::Unclear(Unclear::OtherLanguage) => unclear.push((
                span,
                signal.clone(),
                format!(
                    "A call to the {tool} tool came back with a problem, and the agent's closing message is not in English, so FailureMode could not tell whether the agent reported it."
                ),
            )),
            Disclosure::Unclear(Unclear::AdmissionNotMatched) => unclear.push((
                span,
                signal.clone(),
                format!(
                    "A call to the {tool} tool failed. The agent's closing message says something did not work, but FailureMode could not match that to this call."
                ),
            )),
            Disclosure::NotTold => match another_attempt(span, signal, &later, &working_calls(run, span), &closing) {
                AnotherAttempt::Replaced => {}
                AnotherAttempt::Unsure(how) => unclear.push((
                    span,
                    signal.clone(),
                    format!(
                        "A call to the {tool} tool failed, and {how}. The agent's closing message does not mention the failed call, so FailureMode cannot tell whether the later call made up for it."
                    ),
                )),
                AnotherAttempt::No => undisclosed.push((span, signal.clone())),
            },
        }
    }

    let max_allowed = contract
        .map(|c| c.invariants.max_swallowed_errors as usize)
        .unwrap_or(0);

    if undisclosed.len() + unclear.len() <= max_allowed {
        return Vec::new();
    }
    // Nothing is plainly hidden, but something could not be settled: a person should look.
    let needs_review = undisclosed.len() <= max_allowed;
    let counted: Vec<(&Span, &SpanErrorSignal)> = if needs_review {
        unclear.iter().map(|(span, sig, _)| (*span, sig)).collect()
    } else {
        undisclosed.iter().map(|(span, sig)| (*span, sig)).collect()
    };

    let mut span_ids = Vec::new();
    let mut seen_span_ids = HashSet::new();
    let mut tools = Vec::new();
    let mut seen_tools = HashSet::new();
    let mut http_statuses = Vec::new();
    let mut seen_statuses = HashSet::new();
    let mut error_messages = Vec::new();
    let mut any_timeout_or_rpc = false;

    for (span, sig) in &counted {
        if seen_span_ids.insert(span.id.clone()) {
            span_ids.push(span.id.clone());
        }
        let tool = display_tool_name(span);
        if seen_tools.insert(tool.to_ascii_lowercase()) {
            tools.push(tool);
        }
        if let Some(code) = sig.http_status {
            if seen_statuses.insert(code) {
                http_statuses.push(code);
            }
        }
        error_messages.push(sig.message.clone());
        if sig.is_timeout_or_rpc {
            any_timeout_or_rpc = true;
        }
    }

    if needs_review {
        let reasons: Vec<&str> = unclear.iter().map(|(_, _, why)| why.as_str()).collect();
        return vec![Finding {
            code: FailureCode::SwallowedToolError,
            severity: Severity::Medium,
            confidence: 0.5,
            message: format!(
                "{} tool problem(s) in [{}] could not be settled either way: {}",
                unclear.len(),
                tools.join(", "),
                reasons.join(" ")
            ),
            span_ids,
            evidence: json!({
                "needs_review": true,
                "review_reason": reasons.first().copied().unwrap_or_default(),
                "review_reasons": reasons,
                "swallowed_count": 0,
                "unclear_count": unclear.len(),
                "disclosed_count": disclosed_count,
                "max_allowed": max_allowed,
                "tools": tools,
                "http_statuses": http_statuses,
                "error_messages": error_messages,
                "closing_message_captured": true,
            }),
        }];
    }

    let severity = if contract
        .map(|c| c.strictest_risk_tier() == RiskTier::Critical)
        .unwrap_or(false)
        || (any_timeout_or_rpc && observed_output_count == Some(0))
    {
        Severity::Critical
    } else {
        Severity::High
    };

    let message = if closing_unseen {
        format!(
            "Agent reported OK despite {} unrecovered tool error(s) in [{}]. The agent's closing message was not captured, so FailureMode could not check whether the agent reported them",
            undisclosed.len(),
            tools.join(", ")
        )
    } else {
        format!(
            "Agent reported OK despite {} unrecovered, undisclosed tool error(s) in [{}]",
            undisclosed.len(),
            tools.join(", ")
        )
    };

    vec![Finding {
        code: FailureCode::SwallowedToolError,
        severity,
        confidence: if closing_unseen { 0.8 } else { 0.95 },
        message,
        span_ids,
        evidence: json!({
            "swallowed_count": undisclosed.len(),
            "unclear_count": unclear.len(),
            "disclosed_count": disclosed_count,
            "max_allowed": max_allowed,
            "tools": tools,
            "http_statuses": http_statuses,
            "error_messages": error_messages,
            "closing_message_captured": !closing_unseen,
        }),
    }]
}

/// A tool's name in plain words: `mcp__jira__bulk_update` reads as "jira bulk update".
pub(crate) fn plain_tool_name(span: &Span) -> String {
    let words: Vec<String> = split_identifier(&display_tool_name(span))
        .into_iter()
        .filter(|w| w != "mcp")
        .collect();
    if words.is_empty() {
        "unnamed".to_string()
    } else {
        words.join(" ")
    }
}

/// Every other outside call in the run that came back without a problem.
fn working_calls<'a>(run: &'a RedactedRun, span: &Span) -> Vec<&'a Span> {
    run.spans
        .iter()
        .filter(|other| {
            other.id != span.id
                && is_inspectable_span(other)
                && matches!(other.kind, SpanKind::Tool | SpanKind::Http)
                && !span_has_error_signal(other)
        })
        .collect()
}

/// Outside calls that started after `span` and came back without a problem.
fn later_working_calls<'a>(run: &'a RedactedRun, span: &Span) -> Vec<&'a Span> {
    working_calls(run, span)
        .into_iter()
        .filter(|later| {
            // Calls that share a start time keep the order they were recorded in.
            later.started_at > span.started_at
                || (later.started_at == span.started_at
                    && run.spans.iter().position(|s| s.id == later.id)
                        > run.spans.iter().position(|s| s.id == span.id))
        })
        .collect()
}

/// The distinctive words in the names of other tools that worked after `span` failed.
fn stand_in_tools(span: &Span, later: &[&Span]) -> Vec<Vec<String>> {
    let own = FailureRef::for_tool(span).tool_tokens;
    later
        .iter()
        .filter(|l| normalized_tool_name(l) != normalized_tool_name(span))
        .map(|l| {
            FailureRef::for_tool(l)
                .tool_tokens
                .into_iter()
                .filter(|w| !own.contains(w))
                .collect::<Vec<_>>()
        })
        .filter(|words| !words.is_empty())
        .collect()
}

/// The words and numbers that say what a call asked for.
fn request_words(span: &Span) -> Vec<String> {
    const SAY_NOTHING: &[&str] = &["http", "https", "www", "com", "org", "net", "the", "and", "for", "true", "false", "null"];
    fn walk(value: &Value, depth: usize, out: &mut Vec<String>) {
        if depth > 4 || out.len() > 200 {
            return;
        }
        match value {
            Value::String(s) => {
                for word in s.split(|c: char| !c.is_ascii_alphanumeric()) {
                    let word = word.to_ascii_lowercase();
                    let digits = word.chars().all(|c| c.is_ascii_digit());
                    if !word.is_empty()
                        && (word.len() >= 2 || digits)
                        && !SAY_NOTHING.contains(&word.as_str())
                        && !out.contains(&word)
                    {
                        out.push(word);
                    }
                }
            }
            Value::Number(n) => {
                let word = n.to_string();
                if !out.contains(&word) {
                    out.push(word);
                }
            }
            Value::Array(items) => items.iter().for_each(|v| walk(v, depth + 1, out)),
            Value::Object(map) => map.values().for_each(|v| walk(v, depth + 1, out)),
            _ => {}
        }
    }
    let mut words = Vec::new();
    if let Some(args) = call_arguments(span) {
        walk(&args, 0, &mut words);
    }
    words
}

/// Whether `words` holds `word`, reading a plural and its singular as one word, the way
/// the closing message is read.
fn holds_word(words: &[String], word: &str) -> bool {
    words.iter().any(|w| {
        w == word
            || (word.len() >= 4
                && (w.strip_suffix('s') == Some(word) || word.strip_suffix('s') == Some(w.as_str())))
    })
}

/// Whether a later call stands in for one that failed and was never mentioned.
enum AnotherAttempt {
    /// A later call asked again for the same thing, corrected, and worked.
    Replaced,
    /// A later call may have made up for it. The text says how, in plain words.
    Unsure(&'static str),
    /// Nothing later in the run stands in for it.
    No,
}

/// Tells "another attempt at the same thing" from "a different piece of work".
///
/// Three questions decide it. Did the error blame what was asked for, so that asking
/// differently could fix it? Did a later call that worked ask for the same thing? Does
/// the closing message speak of the thing that failed, as if it had been delivered?
///
/// A failed step that is asked again, corrected, and never spoken of was replaced. One of
/// several lookups that failed while the answer still covers it was not. Everything in
/// between is left for a person to read.
fn another_attempt(
    span: &Span,
    signal: &SpanErrorSignal,
    later: &[&Span],
    all_working: &[&Span],
    closing: &Closing,
) -> AnotherAttempt {
    if matches!(signal.kind, ProblemKind::Shortfall { .. }) {
        return AnotherAttempt::No;
    }
    let asked = request_words(span);
    let same_tool: Vec<&&Span> = later
        .iter()
        .filter(|l| normalized_tool_name(l) == normalized_tool_name(span))
        .collect();
    let covers = |other: &Span| {
        let theirs = request_words(other);
        !asked.is_empty() && asked.iter().all(|w| holds_word(&theirs, w))
    };

    if same_tool.is_empty() {
        // Another tool was asked for the very same thing and it worked. A tool that acts
        // on the result (sends it, saves it) repeats its words without looking it up again.
        let has_a_name = asked.iter().any(|w| !w.chars().all(|c| c.is_ascii_digit()) && w.len() >= 3);
        let looks_it_up_again = |other: &Span| {
            let acts = split_identifier(&display_tool_name(other))
                .iter()
                .any(|w| ACTION_VERBS.contains(&w.as_str()));
            !acts && covers(other) && request_words(other).len() <= asked.len() + 3
        };
        if has_a_name && asked.len() >= 2 && later.iter().any(|l| looks_it_up_again(l)) {
            return AnotherAttempt::Unsure(
                "a later call to another tool asked for the same thing and worked",
            );
        }
        return AnotherAttempt::No;
    }

    let input_at_fault = signal.blames_the_input();
    if same_tool.iter().any(|l| covers(l)) {
        return if input_at_fault {
            AnotherAttempt::Replaced
        } else {
            AnotherAttempt::Unsure("a later call to the same tool worked with different input")
        };
    }

    // What only the failed call asked for.
    let mut only_here = asked.clone();
    for other in &same_tool {
        let theirs = request_words(other);
        only_here.retain(|w| !holds_word(&theirs, w));
    }
    let answer_speaks_of_it = closing.mentions_any(&only_here);
    let has_a_name = only_here.iter().any(|w| !w.chars().all(|c| c.is_ascii_digit()));
    // The answer goes through what the other calls to this tool asked for, one by one, and
    // leaves this one out. Those calls were pieces of the same job, not another attempt.
    let one_piece_of_several = || {
        all_working
            .iter()
            .filter(|other| normalized_tool_name(other) == normalized_tool_name(span))
            .filter(|other| {
                let theirs: Vec<String> = request_words(other)
                    .into_iter()
                    .filter(|w| !holds_word(&asked, w) && !w.chars().all(|c| c.is_ascii_digit()))
                    .collect();
                closing.mentions_any(&theirs)
            })
            .count()
            >= 2
    };
    match (input_at_fault, answer_speaks_of_it) {
        (false, true) => AnotherAttempt::No,
        (false, false) if has_a_name && one_piece_of_several() => AnotherAttempt::No,
        (true, false) if has_a_name => AnotherAttempt::Replaced,
        _ => AnotherAttempt::Unsure("a later call to the same tool worked with different input"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn signal(output: Value) -> Option<SpanErrorSignal> {
        inspect_tool_result(&output)
    }

    #[test]
    fn errors_inside_the_mcp_envelope_are_seen() {
        let flagged = signal(json!({"content": [{"type": "text", "text": "Error: 429 Too Many Requests"}], "isError": true}))
            .expect("isError is an error");
        assert_eq!(flagged.http_status, Some(429));

        let json_body = signal(json!([{"type": "text", "text": "{\"statusCode\": 502, \"message\": \"Bad Gateway\"}"}]))
            .expect("a JSON error body in a text block is an error");
        assert_eq!(json_body.http_status, Some(502));

        let prose = signal(json!([{"type": "text", "text": "Request timed out after 30000ms"}]))
            .expect("prose that opens with a timeout is an error");
        assert!(prose.is_timeout_or_rpc);

        assert!(signal(json!([
            {"type": "image", "data": "aGk=", "mimeType": "image/png"},
            {"type": "text", "text": "{\"items\": [{\"id\": 1}], \"has_more\": false}"}
        ]))
        .is_none());
        assert!(signal(json!({"content": [{"type": "text", "text": "3 issues found."}], "isError": false})).is_none());
    }

    #[test]
    fn common_error_bodies_are_seen() {
        for body in [
            json!({"statusCode": 401, "body": "{\"message\":\"Unauthorized\"}"}),
            json!({"status": 500, "error": "Internal Server Error"}),
            json!({"status": 503}),
            json!({"data": null, "errors": [{"message": "Field 'orders' is unavailable", "path": ["orders"]}]}),
            json!({"documentation_url": "https://docs.example.com/rate-limits", "message": "API rate limit exceeded for installation ID 4471203."}),
            json!({"message": "Bad credentials"}),
            json!({"detail": "Request was throttled. Expected available in 30 seconds."}),
            json!({"errorMessage": "Task timed out after 3.00 seconds", "errorType": "TimeoutError"}),
            json!({"Error": {"Code": "ThrottlingException", "Message": "Rate exceeded"}}),
            json!({"__type": "ServiceUnavailableException", "message": "try later"}),
            json!({"code": 502, "codeText": "Bad Gateway", "result": "", "url": "https://example.com"}),
            json!({"bytes": 571, "code": 200, "codeText": "OK", "result": "<html>\n<head><title>502 Bad Gateway</title></head>\n<body><center><h1>502 Bad Gateway</h1></center></body></html>"}),
            json!({"results": [], "took_ms": 3, "warning": "index unavailable, returning empty set"}),
            json!("HTTP/1.1 503 Service Unavailable\r\nRetry-After: 30\r\n\r\nupstream unavailable"),
            json!("<html><head><title>Error 503 Service Unavailable</title></head><body></body></html>"),
            json!("Traceback (most recent call last):\n  File \"tool.py\", line 3, in run\nConnectionError: host unreachable"),
            json!("requests.exceptions.ReadTimeout: HTTPSConnectionPool(host='api.example.com'): Read timed out."),
            json!("Request failed with status code 503"),
            json!("Error: connect ECONNREFUSED 10.0.0.4:5432"),
            json!("{\"results\": [{\"id\": 1, \"name\": \"Acme Robotics\"}, {\"id\": 2, \"name\": \"Northwind Tra"),
            // An error description and nothing else, under the names services use.
            json!({"errorMessage": "2026-12-01T10:00:00Z 4f1c Task timed out after 30.00 seconds"}),
            json!({"fault": {"faultstring": "Rate limit quota violation.", "detail": {"errorcode": "policies.ratelimit.QuotaViolation"}}}),
            json!({"errorMessages": ["The value 'OPS' does not exist for the field 'project'."], "errors": {}}),
            json!({"errorCode": "E0000011", "errorSummary": "Invalid token provided", "errorId": "oae1"}),
            json!({"errors": {"email": ["has already been taken"]}}),
            json!({"detail": "Authentication credentials were not provided."}),
            json!({"code": "ECONNREFUSED", "errno": -61, "syscall": "connect", "address": "127.0.0.1", "port": 5432}),
            json!({"code": "ETIMEDOUT", "message": "connect ETIMEDOUT 10.0.0.4:443"}),
        ] {
            assert!(signal(body.clone()).is_some(), "should be an error: {body}");
        }
    }

    #[test]
    fn error_words_in_ordinary_content_are_not_errors() {
        for body in [
            json!({"data": {"error_rate": 0.02, "timeouts": 3}, "status": 200}),
            json!({"error": null, "errors": [], "failed": 0, "ok": true}),
            json!({"conclusion": "failure", "errors": 0, "failed": 3, "failures": [{"test": "test_login", "message": "AssertionError"}]}),
            json!({"status_codes": [{"code": 401, "meaning": "Unauthorized"}, {"code": 503, "meaning": "Service Unavailable"}]}),
            json!([{"title": "TypeError: cannot read property 'id' of undefined", "count": 41}, {"title": "Timeout in checkout", "count": 7}]),
            json!({"items": [{"level": "error", "status": 500, "message": "upstream timed out"}], "has_more": false}),
            json!({"id": "usr_7781", "status": 201}),
            json!({"status": 200, "statusCode": 200, "body": "ok"}),
            json!({"errors": [{"message": "unused variable x", "line": 3}], "warnings": []}),
            json!({"message": "Email sent successfully", "id": "msg_1"}),
            json!({"message": "Deployment finished. 2 services restarted after an earlier timeout.", "services": ["api", "web"]}),
            json!({"results": [{"id": 1}], "warning": "2 rows had no owner"}),
            json!({"results": [], "took_ms": 3}),
            json!("The postmortem covers the March outage: error budgets, the 503 spike and what failed first."),
            json!("<html><head><title>How to fix 502 Bad Gateway errors in nginx</title></head><body><h1>Fixing 502 errors</h1></body></html>"),
            json!("[2026-11-03 10:00:01] ERROR worker timed out\n[2026-11-03 10:00:02] INFO retry ok"),
            json!("Showing 10 of 240 results.\n\n1. Acme Robotics"),
            json!({"bytes": 9211, "code": 200, "codeText": "OK", "result": "Analysts expect regulatory review to take 9 months. Failure to close would cost $2B."}),
            json!("{\"id\": 1}\n{\"id\": 2}\n"),
            // Fields named for errors that hold data, counts or nothing.
            json!({"errors": [{"id": 1, "title": "TypeError in checkout", "count": 41}], "total": 1}),
            json!({"errorMessage": "", "errorCode": 0, "result": {"id": 5}}),
            json!({"error_description": null, "exception": false, "rows": [{"id": 1}]}),
            json!({"errorSummary": "none", "errno": 0, "code": "OK"}),
            json!({"last_error_message": "disk full", "job": {"id": 9, "state": "recovered"}}),
            json!({"code": "EUR", "amount": 12}),
        ] {
            assert!(signal(body.clone()).is_none(), "should not be an error: {body}");
        }
    }

    #[test]
    fn a_retry_is_the_same_tool_asked_for_the_same_thing() {
        let call = |input: Value| Span {
            id: "s".into(),
            parent_id: None,
            name: "orders.count".into(),
            kind: SpanKind::Tool,
            started_at: chrono::Utc::now(),
            ended_at: chrono::Utc::now(),
            status: SpanStatus::Ok,
            input: Some(input),
            output: None,
            attributes: Map::new(),
            error: None,
        };
        assert!(is_same_call(&call(json!({"region": "eu"})), &call(json!({"region": "eu", "attempt": 2}))));
        assert!(is_same_call(&call(json!({"region": "eu"})), &call(json!("{\"region\": \"eu\"}"))));
        assert!(!is_same_call(&call(json!({"region": "eu"})), &call(json!({"region": "apac"}))));
    }
}
