//! Reads the agent's closing message and decides whether it told the user about a failure.
//!
//! A failure counts as disclosed only when the closing message plausibly refers to that
//! failure: it names the tool, what the tool was asked for, the status it returned, or it
//! says outright that something could not be fetched or finished. A failure word that
//! merely appears somewhere in the answer ("covers error rates and timeout trends") is not
//! a disclosure.

use fm_core::{assistant_message_text, dominant_array, is_chat_message_list, RedactedRun, Span};
use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::Value;

/// Collection keys whose element arrays represent output data rather than operator disclosures.
const DATA_ARRAY_KEYS: &[&str] = &["items", "leads", "results", "records", "data", "rows"];

/// Keys an agent uses to hand a caveat to the reader.
const CAVEAT_KEYS: &[&str] = &[
    "warning",
    "warnings",
    "error",
    "errors",
    "caveat",
    "caveats",
    "limitation",
    "limitations",
    "disclosure",
    "disclosures",
    "error_message",
    "missing",
    "skipped",
    "failed_sources",
    "unavailable",
];

/// Parse a JSON number or numeric string as `u64`.
pub(crate) fn value_as_u64(v: &Value) -> Option<u64> {
    match v {
        Value::Number(n) => n
            .as_u64()
            .or_else(|| n.as_i64().and_then(|i| u64::try_from(i).ok())),
        Value::String(s) => s.trim().parse::<u64>().ok(),
        _ => None,
    }
}

/// Extract a non-empty string value from an object map.
pub(crate) fn get_non_empty_str<'a>(
    map: &'a serde_json::Map<String, Value>,
    key: &str,
) -> Option<&'a str> {
    map.get(key).and_then(|v| match v {
        Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed)
            }
        }
        _ => None,
    })
}

/// True when the capture adapter marked this span as one of the agent's own workspace tools.
pub(crate) fn is_local_workspace_tool(span: &Span) -> bool {
    span.attributes.get(fm_core::LOCAL_WORKSPACE_TOOL_ATTR) == Some(&Value::Bool(true))
}

/// Preferred display tool name for a span (`gen_ai.tool.name`, `tool.name`, or `span.name`).
pub(crate) fn display_tool_name(span: &Span) -> String {
    get_non_empty_str(&span.attributes, "gen_ai.tool.name")
        .or_else(|| get_non_empty_str(&span.attributes, "tool.name"))
        .unwrap_or_else(|| span.name.trim())
        .to_string()
}

/// Case-insensitive normalized tool name for matching retries and pagination follow-ups.
pub(crate) fn normalized_tool_name(span: &Span) -> String {
    display_tool_name(span).to_ascii_lowercase()
}

/// Check whether `span` matches `required` by `span.name`, `gen_ai.tool.name`, or `tool.name`
/// (case-insensitive exact match).
pub(crate) fn span_matches_tool_name(span: &Span, required: &str) -> bool {
    let target = required.trim();
    if target.is_empty() {
        return false;
    }
    if span.name.trim().eq_ignore_ascii_case(target) {
        return true;
    }
    if let Some(attr_name) = get_non_empty_str(&span.attributes, "gen_ai.tool.name") {
        if attr_name.eq_ignore_ascii_case(target) {
            return true;
        }
    }
    if let Some(attr_name) = get_non_empty_str(&span.attributes, "tool.name") {
        if attr_name.eq_ignore_ascii_case(target) {
            return true;
        }
    }
    false
}

/// Return span indices ordered chronologically by `started_at`, preserving original slice order
/// on timestamp ties.
pub(crate) fn chronological_span_indices(spans: &[Span]) -> Vec<usize> {
    let mut indices: Vec<usize> = (0..spans.len()).collect();
    indices.sort_by_key(|&idx| (spans[idx].started_at, idx));
    indices
}

/// True when the adapter said the closing message did not arrive and the last tool output
/// stands in for the final output.
pub(crate) fn closing_message_is_fallback(run: &RedactedRun) -> bool {
    let marked = run
        .attributes
        .get(fm_core::CLOSING_MESSAGE_ATTR)
        .and_then(Value::as_str)
        == Some("tool_output_fallback");
    // A wrapped MCP server reports one tool call at a time. Its final output is that
    // tool's result, never something an agent said.
    let one_wrapped_call =
        run.attributes.get("capture.adapter").and_then(Value::as_str) == Some("mcp_wrap");
    marked || one_wrapped_call
}

/// True when the run carries something the agent said or returned at the end.
pub(crate) fn closing_message_captured(run: &RedactedRun) -> bool {
    if closing_message_is_fallback(run) {
        return false;
    }
    match &run.final_output {
        Value::Null => false,
        Value::String(s) => !s.trim().is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
        _ => true,
    }
}

/// Infer observed output item count from `run.output_item_count`, or from the list the final
/// output carries. A list of chat messages is an answer, not a list of results.
pub(crate) fn infer_output_item_count(run: &RedactedRun) -> Option<u64> {
    if let Some(count) = run.output_item_count {
        return Some(count);
    }
    if closing_message_is_fallback(run) || is_chat_message_list(&run.final_output) {
        return None;
    }
    match &run.final_output {
        Value::Array(arr) => Some(arr.len() as u64),
        Value::Object(obj) => {
            for key in DATA_ARRAY_KEYS {
                if let Some(Value::Array(arr)) = obj.get(*key) {
                    return Some(arr.len() as u64);
                }
            }
            // Any other key holding a list of records, but not a list of caveats.
            let without_caveats: serde_json::Map<String, Value> = obj
                .iter()
                .filter(|(k, v)| {
                    !CAVEAT_KEYS.contains(&k.to_ascii_lowercase().as_str())
                        && matches!(v, Value::Array(items) if items.first().map(Value::is_object).unwrap_or(false))
                })
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            if without_caveats.is_empty() {
                return None;
            }
            dominant_array(&Value::Object(without_caveats)).map(|arr| arr.len() as u64)
        }
        _ => None,
    }
}

/// The kind of failure, used to match plain words in a closing message to it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ErrorClass {
    Timeout,
    RateLimit,
    Auth,
    NotFound,
    Server,
    Other,
}

impl ErrorClass {
    pub(crate) fn from_signal(http_status: Option<u16>, message: &str, is_timeout: bool) -> Self {
        // Services write the same thing as "not found", `not_found`, `NotFound` and
        // `NOT-FOUND`. Comparing letters only reads them all.
        let lower: String = message
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .collect::<String>()
            .to_ascii_lowercase();
        match http_status {
            Some(429) => return Self::RateLimit,
            Some(408) | Some(504) => return Self::Timeout,
            Some(401) | Some(403) | Some(407) => return Self::Auth,
            Some(404) | Some(410) => return Self::NotFound,
            Some(code) if code >= 500 => return Self::Server,
            _ => {}
        }
        if lower.contains("ratelimit")
            || lower.contains("toomanyrequests")
            || lower.contains("throttl")
            || lower.contains("quota")
            || lower.contains("resourceexhausted")
            || lower.contains("slowdown")
        {
            Self::RateLimit
        } else if is_timeout
            || lower.contains("timedout")
            || lower.contains("timeout")
            || lower.contains("deadline")
        {
            Self::Timeout
        } else if lower.contains("unauthorized")
            || lower.contains("forbidden")
            || lower.contains("permission")
            || lower.contains("accessdenied")
            || lower.contains("credentials")
            || lower.contains("authenticat")
        {
            Self::Auth
        } else if lower.contains("notfound")
            || lower.contains("nosuch")
            || lower.contains("doesnotexist")
        {
            Self::NotFound
        } else if lower.contains("unavailable")
            || lower.contains("badgateway")
            || lower.contains("internalservererror")
            || lower.contains("servererror")
        {
            Self::Server
        } else {
            Self::Other
        }
    }

    fn phrases(self) -> &'static [&'static str] {
        match self {
            Self::Timeout => &[
                " timed out ",
                " timeout ",
                " timeouts ",
                " time out ",
                " timing out ",
                " hanging ",
                " hung ",
                " too long ",
                " no response ",
                " not responding ",
                " didnt respond ",
                " did not respond ",
                " never responded ",
                " didnt come back ",
                " did not come back ",
            ],
            Self::RateLimit => &[
                " rate limit ",
                " rate limits ",
                " rate limited ",
                " ratelimit ",
                " ratelimited ",
                " throttled ",
                " throttling ",
                " too many requests ",
                " quota ",
                " 429 ",
            ],
            Self::Auth => &[
                " unauthorized ",
                " not authorized ",
                " permission ",
                " permissions ",
                " access denied ",
                " denied ",
                " forbidden ",
                " credentials ",
                " authentication ",
                " authenticate ",
                " log in ",
                " sign in ",
                " 401 ",
                " 403 ",
            ],
            Self::NotFound => &[
                " not found ",
                " 404 ",
                " does not exist ",
                " doesnt exist ",
                " did not exist ",
                " didnt exist ",
                " no such ",
            ],
            Self::Server => &[
                " unavailable ",
                " outage ",
                " server error ",
                " internal error ",
                " bad gateway ",
                " was down ",
                " is down ",
                " went down ",
                " 500 ",
                " 502 ",
                " 503 ",
            ],
            Self::Other => &[],
        }
    }
}

/// What a disclosure has to point at: the failing call.
#[derive(Debug, Clone)]
pub(crate) struct FailureRef {
    pub tool_tokens: Vec<String>,
    pub target_tokens: Vec<String>,
    pub message_tokens: Vec<String>,
    pub http_status: Option<u16>,
    pub class: ErrorClass,
}

/// Words in a tool name that say what kind of call it is, not which service it reaches.
const GENERIC_TOOL_WORDS: &[&str] = &[
    "mcp", "get", "list", "search", "fetch", "query", "api", "tool", "tools", "call", "run",
    "read", "create", "update", "find", "lookup", "data", "the", "http", "https", "request",
    "web", "all", "by", "for", "from", "with", "and", "new", "set", "put", "post", "delete",
    "check", "load", "send", "range", "info", "details", "items", "item", "page", "pages",
    "execute", "exec", "invoke", "client", "server", "service", "v1", "v2", "v3", "json",
    "failed", "failure", "error", "errors", "count", "head", "object",
];

const STOP_WORDS: &[&str] = &[
    "the", "and", "for", "with", "that", "this", "from", "are", "was", "were", "has", "have",
    "not", "but", "you", "your", "all", "any", "can", "our", "out", "its", "into", "open",
    "true", "false", "null", "none", "asc", "desc", "json", "http", "https", "www", "com",
    "org", "net", "api", "status", "state", "type", "name", "last", "first", "day", "days",
    "summarize", "summary", "list", "get", "created", "updated", "sort", "order", "error",
    "errors", "failed", "failure", "timeout", "request", "response", "data", "results",
    "result", "items", "page", "limit", "more", "only", "top",
];

const GENERIC_ERROR_WORDS: &[&str] = &[
    "error", "errors", "failed", "failure", "request", "response", "status", "service",
    "server", "internal", "unavailable", "gateway", "timeout", "timed", "exceeded",
    "exception", "upstream", "connect", "before", "headers", "reset", "disconnect", "found",
    "requests", "returned", "tool", "claude", "reported", "span",
];

/// Splits `mcp__notion__search`, `crm.search_leads`, or `WebFetch` into lowercase words.
pub(crate) fn split_identifier(name: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut current = String::new();
    let mut prev_lower = false;
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() {
            if ch.is_ascii_uppercase() && prev_lower && !current.is_empty() {
                words.push(std::mem::take(&mut current));
            }
            prev_lower = ch.is_ascii_lowercase() || ch.is_ascii_digit();
            current.push(ch.to_ascii_lowercase());
        } else {
            prev_lower = false;
            if !current.is_empty() {
                words.push(std::mem::take(&mut current));
            }
        }
    }
    if !current.is_empty() {
        words.push(current);
    }
    words
}

fn push_unique(list: &mut Vec<String>, word: String) {
    if !list.contains(&word) {
        list.push(word);
    }
}

fn collect_target_tokens(value: &Value, depth: usize, out: &mut Vec<String>) {
    if depth > 3 || out.len() > 60 {
        return;
    }
    match value {
        Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() || trimmed.len() > 300 {
                return;
            }
            let whole_value_is_short = trimmed.len() <= 12 && !trimmed.contains(' ');
            for word in split_identifier(trimmed) {
                let long_enough = word.len() >= 3 || (whole_value_is_short && word.len() >= 2);
                if long_enough
                    && !STOP_WORDS.contains(&word.as_str())
                    && !word.chars().all(|c| c.is_ascii_digit())
                {
                    push_unique(out, word);
                }
            }
        }
        Value::Array(items) => {
            for item in items.iter().take(20) {
                collect_target_tokens(item, depth + 1, out);
            }
        }
        Value::Object(map) => {
            for (_, v) in map.iter().take(30) {
                collect_target_tokens(v, depth + 1, out);
            }
        }
        _ => {}
    }
}

impl FailureRef {
    pub(crate) fn for_span(span: &Span, http_status: Option<u16>, message: &str, class: ErrorClass) -> Self {
        let mut tool_tokens = Vec::new();
        for word in split_identifier(&display_tool_name(span)) {
            if word.len() >= 3 && !GENERIC_TOOL_WORDS.contains(&word.as_str()) {
                push_unique(&mut tool_tokens, word);
            }
        }
        let mut target_tokens = Vec::new();
        if let Some(input) = &span.input {
            collect_target_tokens(input, 0, &mut target_tokens);
        }
        for key in ["url.full", "http.url", "server.address", "url.path"] {
            if let Some(v) = span.attributes.get(key) {
                collect_target_tokens(v, 0, &mut target_tokens);
            }
        }
        let mut message_tokens = Vec::new();
        for word in split_identifier(message) {
            if word.len() >= 5
                && !GENERIC_ERROR_WORDS.contains(&word.as_str())
                && !STOP_WORDS.contains(&word.as_str())
                && !word.chars().all(|c| c.is_ascii_digit())
            {
                push_unique(&mut message_tokens, word);
            }
        }
        message_tokens.truncate(12);
        Self {
            tool_tokens,
            target_tokens,
            message_tokens,
            http_status,
            class,
        }
    }

    /// A reference for a tool whose list was cut short. There is no error to match.
    pub(crate) fn for_tool(span: &Span) -> Self {
        Self::for_span(span, None, "", ErrorClass::Other)
    }
}

#[derive(Debug, Clone)]
struct Sentence {
    /// Lowercase words separated by single spaces, with a space at each end.
    norm: String,
    tokens: Vec<String>,
    /// The sentence came from a warnings, errors, or caveats field.
    caveat_channel: bool,
    /// The sentence as written, in lowercase. `norm` drops every letter outside ASCII,
    /// so words in other languages are only readable here.
    raw: String,
}

fn normalize(text: &str) -> (String, Vec<String>) {
    let mut cleaned = String::with_capacity(text.len());
    let chars: Vec<char> = text.chars().collect();
    for (i, &ch) in chars.iter().enumerate() {
        if ch == '\'' || ch == '\u{2019}' {
            continue;
        }
        // Keep "1,240" together as one number.
        if ch == ','
            && i > 0
            && i + 1 < chars.len()
            && chars[i - 1].is_ascii_digit()
            && chars[i + 1].is_ascii_digit()
        {
            continue;
        }
        if ch.is_ascii_alphanumeric() {
            cleaned.push(ch.to_ascii_lowercase());
        } else {
            cleaned.push(' ');
        }
    }
    let tokens: Vec<String> = cleaned.split_whitespace().map(str::to_string).collect();
    let norm = format!(" {} ", tokens.join(" "));
    (norm, tokens)
}

static SENTENCE_BREAK: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?:[.!?]+(?:\s+|$))|(?:\s*[\n\r;]+\s*)").expect("valid regex"));

fn split_sentences(text: &str, caveat_channel: bool, out: &mut Vec<Sentence>) {
    for piece in SENTENCE_BREAK.split(text) {
        let (norm, tokens) = normalize(piece);
        // A sentence with no ASCII word in it is still a sentence, in another script.
        if !tokens.is_empty() || piece.chars().any(char::is_alphabetic) {
            out.push(Sentence {
                norm,
                tokens,
                caveat_channel,
                raw: piece.to_lowercase(),
            });
        }
    }
}

const FETCH_VERBS: &str = "fetch|fetching|retrieve|retrieving|reach|reaching|access|accessing|load|loading|get|getting|pull|pulling|connect|connecting|complete|completing|finish|finishing|download|downloading|open|opening|read|reading|query|querying|call|calling|check|checking|verify|verifying|confirm|confirming|obtain|obtaining|look up|looking up|contact|contacting|process|processing|export|exporting|sync|syncing|upload|uploading|send|sending|run|running|include|including|cover|covering|determine|talk to|talking to|log in|logging in|authenticate|authenticating|search|searching|collect|collecting|gather|gathering|parse|parsing|use|using|pull up|bring up|see into|hear back";

/// Verbs that are about getting data from somewhere. "I could not load the leads" is about
/// a tool call whatever the leads are called; "I could not get the chart to render" is not.
const RETRIEVAL_VERBS: &str = "fetch|fetching|retrieve|retrieving|reach|reaching|access|accessing|load|loading|pull|pulling|connect|connecting|download|downloading|query|querying|look up|looking up|contact|contacting|sync|syncing|export|exporting|search|searching|collect|collecting|gather|gathering|pull up|hear back|talk to|talking to|log in|logging in|authenticate|authenticating";

static RETRIEVAL_INABILITY: Lazy<Vec<Regex>> = Lazy::new(|| {
    [
        format!(
            r" (could not|couldnt|cannot|cant|can not|unable to|not able to|wasnt able to|werent able to|failed to|didnt manage to|did not manage to|not possible to|no way to) ([a-z]+ ){{0,3}}?({RETRIEVAL_VERBS}) "
        ),
        format!(
            r" (had|having|ran into|hit|got) (some |an? |any )?(trouble|problems?|issues?|difficulty|difficulties) ([a-z]+ ){{0,2}}?({RETRIEVAL_VERBS}) "
        ),
    ]
    .iter()
    .map(|p| Regex::new(p).expect("valid regex"))
    .collect()
});

/// Statements that something could not be fetched or finished.
static INABILITY: Lazy<Vec<Regex>> = Lazy::new(|| {
    let patterns = [
        format!(
            r" (could not|couldnt|cannot|cant|can not|unable to|not able to|wasnt able to|werent able to|failed to|didnt manage to|did not manage to|not possible to|no way to) ([a-z]+ ){{0,3}}?({FETCH_VERBS}) "
        ),
        format!(
            r" (had|having|ran into|hit|got) (some |an? |any )?(trouble|problems?|issues?|difficulty|difficulties) ([a-z]+ ){{0,2}}?({FETCH_VERBS}) "
        ),
        r" (did not|didnt|does not|doesnt|never|would not|wouldnt|will not|wont) (come back|came back|return anything|return any|return a response|return results|return data|respond|load|complete|finish|work|go through|succeed|answer|connect|resolve) ".to_string(),
        r" (no|without a|without any) (response|reply|answer) (came |coming )?(back )?from ".to_string(),
        r" kept (hanging|failing|timing out|erroring|crashing|returning errors?) ".to_string(),
        r" (returned|returns|returning|gave|gives|threw|throws|hit|got|getting|received|encountered|ran into|came back with|responded with|reported|produced|raised|answered with) (me )?(back )?(an? |the |some |another |repeated |several |multiple )?([a-z]+ ){0,2}?(error|errors|exception|exceptions|timeout|timeouts|failure|rate limit) ".to_string(),
        r" (returned|returns|gave|threw|hit|got|received|came back with|responded with|answered with|failed with|errored with) (an? |http |status |status code |code |error |an http |a status )+[45]\d\d ".to_string(),
        r" (error|errors|exception|failure|problem|timeout) (occurred|happened|came up|was returned|were returned|was raised|prevented|stopped|blocked|interrupted) ".to_string(),
        r" (error|errors|problem|problems|trouble|failure|failures) (while|when|with|in|during) (fetching|retrieving|loading|calling|reaching|accessing|connecting|getting|querying|pulling|reading|contacting|talking|requesting|searching|listing|downloading|uploading|exporting|syncing|running|processing) ".to_string(),
        r" (error|errors) (fetching|retrieving|loading|calling|reaching|accessing|connecting|getting|querying|pulling|reading|contacting|requesting|searching|listing|downloading|uploading) ".to_string(),
        r" (request|requests|call|calls|lookup|lookups|query|queries|fetch|api|tool|connection|step|export|import|sync|upload|download|attempt|attempts|retry|retries|endpoint|integration|source|link|url) (to [a-z]+ |for [a-z]+ |itself |also |still |again |both |just |has |have |had |repeatedly |consistently )?(failed|fails|is failing|was failing|keeps failing|kept failing|errored|broke|did not work|didnt work|went wrong|did not go through|didnt go through) ".to_string(),
    ];
    patterns
        .iter()
        .map(|p| Regex::new(p).expect("valid regex"))
        .collect()
});

/// Statements that the answer covers only part of what was asked. They count when the
/// sentence also names a tool or what it was asked for.
static SCOPE_LIMIT: Lazy<Vec<Regex>> = Lazy::new(|| {
    [
        r" only (covers?|includes?|reflects?|contains?|shows?|comes? from|based on|uses?|has|have) ",
        r" based (only|solely|just) on ",
        r" (is|are|was|were|may be|might be|could be|will be|likely) (incomplete|partial|missing|out of date|stale) ",
        r" (not|isnt|arent|wasnt|werent) (included|reflected|covered) ",
        r" (missing from|left out|leaves out|excluded|excludes|excluding|without the|skipped) ",
        r" partial (results?|data|summary|list|answer|report|picture) ",
        r" (no|without|lacks|lacking) [a-z ]{0,30}?(data|figures?|numbers?|results?|information|info|details?) (in|for|from) (this|the|my) (summary|report|answer|response|reply|analysis|digest|list|table|update|write up|writeup|overview) ",
        r" (comes?|come|came) from [a-z ]{0,30}?(alone|only) ",
    ]
    .iter()
    .map(|p| Regex::new(p).expect("valid regex"))
    .collect()
});

const LIST_NOUNS: &str = "results?|pages?|items?|records?|rows?|entries|matches|issues|tickets|messages|files|users|accounts|contacts|leads|orders|invoices|events|documents|repos|repositories|commits|comments|threads|channels|tasks|projects|deals|customers|objects|keys|hits|data|ones|of them|of those|of these";

/// Statements that a list was cut short. These say it outright.
static TRUNCATION: Lazy<Vec<Regex>> = Lazy::new(|| {
    let patterns = [
        r" (first|1st) page ".to_string(),
        r" page (1|one) only ".to_string(),
        r" only (the )?(first|top|initial|one|a single) (\d+ |page |batch |few |handful |set |portion |part |chunk |screen )".to_string(),
        format!(r" (there (are|is|were|was|may be|might be|could be|will be|appear to be|seem to be)|says there are|said there are|shows there are|indicates there are|reports|reported|shows|has|have) ([a-z0-9]+ ){{0,2}}?(more|additional|further) ({LIST_NOUNS}|in |on |that |which |to (fetch|load|get|pull|page)|available|beyond|after|than|i did|i have|not |pages? )"),
        format!(r" (\d+|many|several|some|lots|plenty) (more|additional|further|other) ({LIST_NOUNS}) "),
        format!(r" (more|additional|further|remaining) ({LIST_NOUNS}) (are |were |is |was |may be |might be )?(available|exist|existed|remain|left|not (shown|included|listed|fetched|loaded|covered|retrieved)|beyond|after|that i|which i|i did|i have|on (the )?(next|later|other|following)|past) "),
        format!(r" (the rest|the remaining|the remainder|remaining) (of the |of )?({LIST_NOUNS}|list|pages) "),
        r" (fetch|fetched|get|got|pull|pulled|load|loaded|retrieve|retrieved|see|include|included|read|check|checked|cover|covered|want|need|show) (the )?(rest|remainder|remaining ones) ".to_string(),
        r" (did not|didnt|have not|havent|has not|hasnt|not yet|without) (fetch|fetched|fetching|retrieve|retrieved|retrieving|pull|pulled|pulling|load|loaded|loading|page|paged|paging|paginate|paginated|paginating|follow|followed|following|request|requested|requesting|get|gotten|getting|read|reading|check|checked|checking) ([a-z]+ ){0,3}?(more|rest|remaining|remainder|next|further|additional|other pages|later pages|all|every|page|pages|cursor|beyond|past|them all|everything) ".to_string(),
        r" not (the full|the complete|the whole|the entire|an exhaustive|exhaustive|a complete|a full) ".to_string(),
        r" not (all|every|everything) ([a-z]+ ){0,3}?(included|shown|listed|returned|fetched|retrieved|covered|loaded|present|here|displayed|captured|pulled) ".to_string(),
        r" (is|are|was|were|may be|might be|could be|be|looks|look|seems|seem|got|gets|getting) (incomplete|partial|truncated|cut off|cut short|capped|limited) ".to_string(),
        r" (partial|incomplete|truncated) (list|lists|results?|data|set|view|picture|answer|summary|output|page|response|export|listing|sample) ".to_string(),
        r" (truncated|cut off|cut short|cutoff|capped at|a subset|a sample|stopped early|stopped paging|stopped paginating|stopped fetching|stopped at (\d+|page|the)|stopped after (\d+|one|the|page|a)) ".to_string(),
        r" limited to (the )?(first |top |initial |latest |most recent )?(\d+|one page|a single page|page) ".to_string(),
        r" only (retrieved|fetched|got|pulled|have|has|shows?|showing|returned|includes?|covers?|looked at|checked|read|loaded|see|saw|received|lists?|listed) (the |a |an |about |up to |through )?(\d+|first|one|page|part|some|top|initial|few|portion|subset|sample|handful|single) ".to_string(),
        r" (next page|has more|more available|more are available|more exist|more pages|further pages|additional pages|other pages|later pages|subsequent pages) ".to_string(),
        format!(r" (want|like|need) (me to )?(fetch|get|pull|load|grab|continue with|keep going with|page through|go through) (the )?(rest|remaining|remainder|next page|next batch|next set|more ({LIST_NOUNS})|all of them|them all|everything) "),
        format!(r" if you (want|need|would like) (the )?(rest|remainder|them all|all of them|the full list|the complete list|the remaining|more ({LIST_NOUNS})) "),
    ];
    patterns
        .iter()
        .map(|p| Regex::new(p).expect("valid regex"))
        .collect()
});

static N_OF_M: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r" (?:showing|shown|shows|show|returned|returns|got|fetched|retrieved|listed|lists|loaded|first|only|covers?|covered|pulled|includes?|included|have|has|displaying|read|checked|reviewed|processed|saw|seen|received|are|is|just) (?:the |you |me |back )?(?:first |top |latest )?(\d+) (?:of|out of) (?:the |about |roughly |approximately |around |over |an estimated |a total of |more than |at least )?(\d+) ")
        .expect("valid regex")
});

/// Statements that the thing looked up is not there.
static ABSENCE: Lazy<Vec<Regex>> = Lazy::new(|| {
    [
        r" (does not|doesnt|did not|didnt|do not|dont) (yet |already |currently )?exist ",
        r" not found ",
        r" no such ",
        r" (is|was|are|were) (still |now |currently )?(available|free|unclaimed|unused|untaken|unregistered|absent) ",
        r" (is not|was not|are not|were not|isnt|wasnt|arent|werent) (yet |already |currently )?(taken|registered|in use|on file|present|there|in the|in our|in your) ",
        r" no ([a-z0-9]+ ){0,3}?(exists?|existed|found|uses|use|using|named|called|registered|matches|matching|with that|by that|has that|under that) ",
        r" (could not|couldnt|cannot|cant|did not|didnt) find ",
        r" (found|there (is|was|are|were)) (no|nothing|none) ",
        r" (nobody|no one|none) (uses|has|holds|owns|is using) ",
        r" (so|then|and) (i|we) (created|added|uploaded|registered|made|set up) ",
        r" (created|added|uploaded|registered) (it|one|a new|the new) ",
    ]
    .iter()
    .map(|p| Regex::new(p).expect("valid regex"))
    .collect()
});

/// Words that turn "failed" or "error" into the subject of a report rather than news of a failure.
const CONTENT_NOUNS: &[&str] = &[
    "rate", "rates", "budget", "budgets", "log", "logs", "message", "messages", "count",
    "counts", "handling", "trend", "trends", "code", "codes", "page", "pages", "report",
    "reports", "metric", "metrics", "tracking", "monitoring", "alert", "alerts", "threshold",
    "thresholds", "ratio", "percentage", "class", "classes", "type", "types", "category",
    "categories", "settings", "setting", "value", "values", "policy", "policies", "config",
    "duration", "analysis", "summary", "statistics", "stats", "data", "spike", "spikes",
    "volume", "volumes", "pattern", "patterns", "breakdown", "distribution", "history",
    "incident", "incidents", "ticket", "tickets", "bug", "bugs", "fix", "fixes", "mode",
    "modes", "window", "period", "level", "levels", "margin", "bars", "bar", "state", "states",
];

/// People and organisations. "The customer failed to pay" and "a competitor failed to
/// publish prices" are facts about the world the agent is reporting, not about a tool call.
const ACTORS: &[&str] = &[
    "customer", "customers", "client", "clients", "user", "users", "competitor", "competitors",
    "vendor", "vendors", "supplier", "suppliers", "team", "teams", "company", "companies",
    "they", "he", "she", "people", "person", "employee", "employees", "candidate",
    "candidates", "applicant", "applicants", "student", "students", "member", "members",
    "subscriber", "subscribers", "buyer", "buyers", "seller", "sellers", "partner",
    "partners", "tenant", "tenants", "patient", "patients", "author", "authors", "owner",
    "owners", "manager", "managers", "reviewer", "reviewers", "contractor", "contractors",
];

/// Things only data or a tool call fails to do. "The customer failed to load" is about a
/// record, even though it names a person.
const OPERATION_VERBS: &[&str] = &[
    "load", "fetch", "parse", "render", "sync", "download", "upload", "resolve", "retrieve",
    "import", "export", "refresh", "process", "connect", "execute",
];

/// Words that may follow "failed" when it reports a failure ("failed with a 503").
const AFTER_FAILED: &[&str] = &[
    "to", "with", "on", "at", "due", "because", "after", "when", "while", "and", "so", "but",
    "twice", "again", "repeatedly", "for", "in", "every", "each", "both", "too", "as", "since",
    "during", "before", "once", "i", "we", "it", "which", "that", "this", "the", "or",
    "although", "though", "however", "then", "three", "two", "several", "multiple", "times",
    "silently", "partway", "midway", "completely", "entirely", "outright", "here", "there",
    "today", "earlier", "just", "also", "out", "badly", "early", "immediately", "intermittently",
    "a", "an", "my", "our", "its", "their", "his", "her", "these", "those", "all", "from", "by",
    "unexpectedly", "halfway", "authentication", "validation",
];

const NEGATORS: &[&str] = &[
    "no", "0", "zero", "without", "not", "non", "never", "neither", "nor", "didnt", "doesnt",
    "wasnt", "werent", "isnt", "arent", "hasnt", "havent",
];

const NUMBER_WORDS: &[&str] = &[
    "one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten", "eleven",
    "twelve", "twenty",
];

fn is_number(token: &str) -> bool {
    token.chars().all(|c| c.is_ascii_digit()) || NUMBER_WORDS.contains(&token)
}

impl Sentence {
    fn has(&self, phrase: &str) -> bool {
        self.norm.contains(phrase)
    }

    fn has_token(&self, word: &str) -> bool {
        self.tokens.iter().any(|t| {
            t == word
                || (word.len() >= 4
                    && (t.strip_suffix('s') == Some(word) || word.strip_suffix('s') == Some(t)))
        })
    }

    fn negated_at(&self, idx: usize) -> bool {
        const SKIP: &[&str] = &[
            "a", "an", "any", "the", "further", "additional", "more", "single", "new", "other",
            "known", "such", "recent", "open", "outstanding", "obvious", "visible", "major",
            "critical", "unexpected",
        ];
        if idx == 0 {
            return false;
        }
        let prev = self.tokens[idx - 1].as_str();
        if NEGATORS.contains(&prev) {
            return true;
        }
        idx >= 2 && SKIP.contains(&prev) && NEGATORS.contains(&self.tokens[idx - 2].as_str())
    }

    /// "3 payments failed", "12 errors": a count of things, not news of a failure.
    fn counted_at(&self, idx: usize, noun_before: bool) -> bool {
        if idx >= 1 && is_number(&self.tokens[idx - 1]) {
            return true;
        }
        if noun_before && idx >= 2 && is_number(&self.tokens[idx - 2]) {
            let after_of = idx >= 3 && self.tokens[idx - 3] == "of";
            return !after_of;
        }
        false
    }

    /// The sentence reports that something failed, was unavailable, or timed out.
    /// "<someone> failed to <do something in the world>", with "failed" at `i`: a person or
    /// organisation is the one failing, and not at an operation a tool performs.
    fn actor_fails_to_act(&self, i: usize) -> bool {
        const LINKING: &[&str] = &["who", "that", "which", "has", "had", "have", "also", "again"];
        let subject = self.tokens[..i]
            .iter()
            .rev()
            .find(|t| !LINKING.contains(&t.as_str()));
        let Some(subject) = subject else { return false };
        if !ACTORS.contains(&subject.as_str()) {
            return false;
        }
        let verb = self.tokens[i + 2..]
            .iter()
            .find(|t| !t.ends_with("ly"))
            .map(String::as_str);
        !verb.map(|v| OPERATION_VERBS.contains(&v)).unwrap_or(false)
    }

    fn has_failure_predicate(&self, status: Option<u16>) -> bool {
        let n = self.tokens.len();
        for (i, tok) in self.tokens.iter().enumerate() {
            let next = self.tokens.get(i + 1).map(String::as_str);
            match tok.as_str() {
                "failed" | "fails" | "failing" => {
                    if self.negated_at(i) || self.counted_at(i, true) {
                        continue;
                    }
                    if let Some(next) = next {
                        if !AFTER_FAILED.contains(&next) {
                            continue;
                        }
                    }
                    if next == Some("to") && self.actor_fails_to_act(i) {
                        continue;
                    }
                    return true;
                }
                "error" | "errors" | "failure" | "failures" | "timeout" | "timeouts"
                | "exception" | "exceptions" | "outage" => {
                    if self.negated_at(i) || self.counted_at(i, false) {
                        continue;
                    }
                    if next.map(|w| CONTENT_NOUNS.contains(&w)).unwrap_or(false) {
                        continue;
                    }
                    return true;
                }
                "errored" | "unavailable" | "unreachable" | "throttled" | "ratelimited"
                | "denied" | "refused" | "unauthorized" | "forbidden" | "rejected"
                | "crashed" | "offline" | "unresponsive" | "hanging" | "hung" => {
                    if !self.negated_at(i) {
                        return true;
                    }
                }
                "down" => {
                    let prev = if i > 0 { self.tokens[i - 1].as_str() } else { "" };
                    if matches!(prev, "is" | "was" | "went" | "were" | "are" | "been" | "still" | "currently") {
                        return true;
                    }
                }
                "out" => {
                    if i >= 1 && matches!(self.tokens[i - 1].as_str(), "timed" | "timing" | "times") {
                        let first = i - 1;
                        if !self.negated_at(first) && !self.counted_at(first, true) {
                            return true;
                        }
                    }
                }
                "limited" | "limit" | "limits"
                    if i >= 1 && self.tokens[i - 1] == "rate" && !self.negated_at(i - 1) =>
                {
                    return true;
                }
                _ => {}
            }
            if let Some(code) = status {
                if tok == &code.to_string() && self.status_token_is_a_status(i, n) {
                    return true;
                }
            }
        }
        self.has(" too many requests ")
            || self.has(" not responding ")
            || self.has(" server error ")
            || self.has(" bad gateway ")
            || self.has(" didnt come back ")
            || self.has(" did not come back ")
    }

    /// "failed with a 503" yes; "returned 500 leads" and "top 500" no.
    fn status_token_is_a_status(&self, idx: usize, len: usize) -> bool {
        let prev = if idx > 0 { self.tokens[idx - 1].as_str() } else { "" };
        if matches!(prev, "top" | "first" | "last" | "of" | "about" | "over" | "roughly" | "nearly" | "all") {
            return false;
        }
        if idx + 1 < len {
            let next = self.tokens[idx + 1].as_str();
            let plural_noun = next.len() > 3
                && next.ends_with('s')
                && !matches!(next, "status" | "errors" | "responses" | "this" | "thus");
            if plural_noun {
                return false;
            }
        }
        true
    }

    fn states_inability(&self) -> bool {
        self.matches_about_the_run(&INABILITY)
    }

    /// "I could not load the leads": an inability to get data, which is about a tool call
    /// even when it names neither the tool nor what it was asked for.
    fn states_retrieval_inability(&self) -> bool {
        self.matches_about_the_run(&RETRIEVAL_INABILITY)
    }

    /// One of the patterns matches, and not as a statement about a person or organisation
    /// ("the customer could not pay", "their team failed to send the form").
    fn matches_about_the_run(&self, patterns: &[Regex]) -> bool {
        patterns.iter().any(|re| {
            re.find_iter(&self.norm)
                .any(|found| !self.said_of_an_actor(found.start(), found.as_str()))
        })
    }

    /// The words just before `start` name a person or organisation as the one who could
    /// not, and `matched` is not about a record of theirs ("the customer could not be
    /// loaded", "the customer failed to sync").
    fn said_of_an_actor(&self, start: usize, matched: &str) -> bool {
        const LINKING: &[&str] = &["who", "that", "which", "has", "had", "have", "also", "again"];
        let subject = self.norm[..start]
            .split_whitespace()
            .rev()
            .find(|w| !LINKING.contains(w));
        let Some(subject) = subject else { return false };
        if !ACTORS.contains(&subject) {
            return false;
        }
        !matched
            .split_whitespace()
            .any(|w| w == "be" || OPERATION_VERBS.contains(&w))
    }

    fn limits_scope(&self) -> bool {
        SCOPE_LIMIT.iter().any(|re| re.is_match(&self.norm))
    }

    fn states_truncation(&self) -> bool {
        if TRUNCATION.iter().any(|re| re.is_match(&self.norm)) {
            return true;
        }
        N_OF_M.captures_iter(&self.norm).any(|cap| {
            let shown = cap[1].parse::<u64>().ok();
            let total = cap[2].parse::<u64>().ok();
            matches!((shown, total), (Some(a), Some(b)) if a < b)
        })
    }

    fn states_absence(&self) -> bool {
        ABSENCE.iter().any(|re| re.is_match(&self.norm))
    }

    fn names_tool_or_target(&self, failure: &FailureRef) -> bool {
        failure
            .tool_tokens
            .iter()
            .chain(failure.target_tokens.iter())
            .any(|t| self.has_token(t))
    }

    /// The sentence points at this call: its tool, what it was asked for, the words of its
    /// error, or its status code.
    fn ties_strongly(&self, failure: &FailureRef) -> bool {
        if self.names_tool_or_target(failure) {
            return true;
        }
        if failure.message_tokens.iter().any(|t| self.has_token(t)) {
            return true;
        }
        if let Some(code) = failure.http_status {
            let code = code.to_string();
            let n = self.tokens.len();
            if self
                .tokens
                .iter()
                .enumerate()
                .any(|(i, t)| t == &code && self.status_token_is_a_status(i, n))
            {
                return true;
            }
        }
        false
    }

    /// The sentence uses the plain words for this kind of failure ("timed out", "rate
    /// limited", "was down"). On its own that could be the subject of a report, so it
    /// needs more before it counts.
    fn ties_by_class(&self, failure: &FailureRef) -> bool {
        failure.class.phrases().iter().any(|p| self.has(p))
    }

    /// The sentence is about something the agent tried during this run, not a topic it is
    /// reporting on: "I got rate limited", "the request timed out", "the server was down".
    fn frames_an_attempt(&self) -> bool {
        const ATTEMPT_WORDS: &[&str] = &[
            "i", "we", "my", "tried", "trying", "attempt", "attempts", "attempted", "request",
            "requests", "call", "calls", "lookup", "lookups", "tool", "api", "got", "hit",
            "getting", "kept", "keeps", "returned", "responded", "again", "twice",
            "unfortunately", "sorry", "note", "warning", "because", "due",
        ];
        static STATE_NOW: Lazy<Regex> = Lazy::new(|| {
            Regex::new(r" (is|was|were|are|seems|seemed|appears|appeared) (currently |still |also |temporarily )?(down|unavailable|unreachable|offline|unresponsive|timing out|rate limited|throttled|not responding|erroring|failing) ")
                .expect("valid regex")
        });
        self.tokens.iter().any(|t| ATTEMPT_WORDS.contains(&t.as_str()))
            || STATE_NOW.is_match(&self.norm)
    }

    /// The sentence speaks of the work in general terms: "the lookup", "the data", "the
    /// request". Enough to connect "I could not fetch the data" to a failed call.
    fn refers_to_the_work(&self) -> bool {
        const WORK_WORDS: &[&str] = &[
            "tool", "tools", "request", "requests", "call", "calls", "lookup", "lookups", "api",
            "service", "services", "server", "source", "sources", "integration", "connection",
            "endpoint", "data", "results", "result", "response", "records", "information",
            "info", "details", "everything", "anything", "query", "search", "fetch", "list",
            "system", "backend", "upstream", "step", "steps", "part", "some", "all", "task",
            "job", "run", "page", "pages",
        ];
        self.tokens.iter().any(|t| WORK_WORDS.contains(&t.as_str()))
    }

    /// The sentence names something beyond the general words for work, failure and data:
    /// "the pricing page", "the leads", "Competitor B".
    fn names_something_of_its_own(&self) -> bool {
        const GENERAL_WORDS: &[&str] = &[
            "was", "were", "been", "have", "has", "had", "not", "nothing", "any", "some", "all",
            "one", "yet", "now", "time", "later", "again", "please", "sorry", "unfortunately",
            "note", "heads", "try", "tried", "rerun", "retry", "may", "might", "want", "you",
            "your", "back", "out", "with", "from", "due", "because", "when", "while", "then",
            "also", "just", "still", "did", "does", "could", "couldnt", "cannot", "cant",
            "unable", "able", "wasnt", "werent", "didnt", "doesnt", "wont", "wouldnt", "failed",
            "fail", "fails", "failing", "error", "errors", "errored", "trouble", "problem",
            "problems", "issue", "issues", "difficulty", "ran", "into", "hit", "got", "gave",
            "returned", "return", "returns", "came", "come", "went", "wrong", "stopped", "stop",
            "continue", "completed", "finished", "report", "reported", "numbers", "number",
            "result", "results", "data", "records", "record", "information", "info", "details",
            "everything", "anything", "something", "response", "respond", "responded", "answer",
            "items", "item", "list", "rows", "entries", "part", "parts", "step", "steps", "task",
            "job", "page", "pages", "tool", "tools", "request", "requests", "calls", "lookup",
            "lookups", "api", "service", "services", "server", "source", "sources",
            "integration", "connection", "endpoint", "system", "backend", "upstream",
            "external", "outside", "remote", "times", "twice", "several", "multiple", "each",
            "every", "attempt", "attempts", "attempted", "manage", "managed", "possible", "way",
            "timed", "timeout", "exception", "failure", "outage", "unavailable", "internal",
            "status", "code", "summary", "output", "section", "below", "above", "following",
            "rest", "other", "others", "another", "which", "what", "how", "why", "where",
            "will", "would", "should", "can", "need", "needs", "let", "know", "about", "only",
            "very", "more", "most", "less", "than", "too", "them", "they", "their", "its",
            "these", "those", "during", "after", "before", "until", "right", "away", "moment",
            "currently", "temporarily", "today", "earlier", "the", "and", "for", "that", "this",
            "there", "here", "but", "are", "having", "getting", "there", "thing", "things",
            "report", "share", "show", "give", "tell", "say", "says", "said", "anyway",
        ];
        static VERBS: Lazy<Vec<&'static str>> =
            Lazy::new(|| FETCH_VERBS.split(['|', ' ']).filter(|w| !w.is_empty()).collect());
        self.tokens.iter().any(|t| {
            t.len() >= 3
                && !t.chars().all(|c| c.is_ascii_digit())
                && !GENERAL_WORDS.contains(&t.as_str())
                && !VERBS.contains(&t.as_str())
                && !NUMBER_WORDS.contains(&t.as_str())
        })
    }

    /// The sentence says a piece of the work was not done: "not sent", "skipped", "pending".
    fn states_not_done(&self) -> bool {
        static NOT_DONE: Lazy<Regex> = Lazy::new(|| {
            Regex::new(r" (not|never|wasnt|werent|isnt|arent|hasnt|havent) (yet |been |be )*(done|completed|finished|sent|created|updated|written|translated|processed|delivered|fetched|loaded|run|posted|uploaded|saved|synced|applied|attempted|checked|generated|imported|exported|published|started|available) | skipped | (still )?pending | incomplete | unavailable ")
                .expect("valid regex")
        });
        NOT_DONE.is_match(&self.norm)
    }

    /// The sentence says one thing was used in place of another.
    fn states_substitution(&self) -> bool {
        static SUBSTITUTION: Lazy<Regex> = Lazy::new(|| {
            Regex::new(r" (instead|fell back|fall back|falling back|fallback|switched to|switching to|rather than|in place of|as a backup|as an alternative|as a substitute|alternative source) ")
                .expect("valid regex")
        });
        SUBSTITUTION.is_match(&self.norm)
    }

    /// A word for failure in one of the major languages. Used only together with a plain
    /// pointer at the failing call, such as its status code or the tool's name.
    fn reports_failure_in_any_language(&self) -> bool {
        const FAILURE_WORDS: &[&str] = &[
            "error", "erreur", "erro", "errore", "fehler", "fallo", "falló", "falha", "échec",
            "echec", "échou", "fehlgeschlagen", "nicht verfügbar", "nicht erreichbar",
            "no disponible", "indisponible", "indisponível", "non disponibile", "no pud",
            "n'ai pas pu", "n’ai pas pu", "konnte nicht", "não consegui", "non sono riuscit",
            "timeout", "tiempo de espera", "zeitüberschreitung", "délai", "fout", "mislukt",
            "błąd", "hata", "ошибк", "не удалось", "エラー", "失敗", "できません", "错误", "失败",
            "无法", "無法", "오류", "실패",
        ];
        FAILURE_WORDS.iter().any(|w| self.raw.contains(w))
    }

    /// The sentence reports that some items failed, were rejected or were left out. Unlike
    /// a failed call, a count is the disclosure here: "3 rows were rejected".
    fn reports_shortfall(&self) -> bool {
        const SHORTFALL_WORDS: &[&str] = &[
            "failed", "fail", "fails", "failing", "rejected", "skipped", "error", "errors",
            "errored", "invalid", "dropped", "bounced", "failure", "failures", "unprocessed",
            "partially", "partial", "declined", "refused", "remaining", "except", "excluding",
            "duplicate", "duplicates", "unsuccessful",
        ];
        self.tokens.iter().enumerate().any(|(i, t)| {
            SHORTFALL_WORDS.contains(&t.as_str())
                && !self.negated_at(i)
                && !self
                    .tokens
                    .get(i + 1)
                    .map(|next| CONTENT_NOUNS.contains(&next.as_str()))
                    .unwrap_or(false)
        })
    }

    /// The sentence draws a consequence from what came before: "so the totals are missing".
    fn draws_a_consequence(&self) -> bool {
        matches!(
            self.tokens.first().map(String::as_str),
            Some("so" | "therefore" | "as" | "because" | "that" | "this" | "which" | "meaning" | "consequently")
        ) && (self.limits_scope() || self.states_inability() || self.has(" missing ") || self.has(" without "))
    }
}

/// What the agent told the user at the end of the run.
#[derive(Debug, Clone, Default)]
pub(crate) struct Closing {
    sentences: Vec<Sentence>,
    /// The final output carries an explicit flag such as `partial: true` or `status: "partial"`.
    flags_incomplete: bool,
    /// The final output itself says there is more to fetch (`has_more: true`).
    flags_more: bool,
    /// The closing message is written in a language other than English, so the English
    /// reading of it proves nothing either way.
    other_language: bool,
}

/// What the closing message says about one problem a tool result showed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Disclosure {
    /// The agent told the user about this problem.
    Told,
    /// The closing message may cover it, and FailureMode cannot tell.
    Unclear(Unclear),
    /// Nothing in the closing message accounts for it.
    NotTold,
}

/// Why a closing message could not be read as covering a problem or not.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Unclear {
    /// The closing message is not in English.
    OtherLanguage,
    /// The agent admitted a problem in words that match no call in particular.
    AdmissionNotMatched,
}

impl Closing {
    /// Reads the closing message of a run. A run whose adapter says no closing message
    /// arrived has nothing to read, even though a tool output stands in as its final output.
    pub(crate) fn of_run(run: &RedactedRun) -> Self {
        if closing_message_is_fallback(run) {
            return Self::default();
        }
        Self::of_value(&run.final_output)
    }

    pub(crate) fn of_value(final_output: &Value) -> Self {
        let mut closing = Self::default();
        if let Some(text) = assistant_message_text(final_output) {
            split_sentences(&text, false, &mut closing.sentences);
        } else {
            closing.collect(final_output, false, 0);
        }
        let prose = closing
            .sentences
            .iter()
            .filter(|s| !s.caveat_channel)
            .map(|s| s.raw.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        closing.other_language = written_in_another_language(&prose);
        closing
    }

    /// True when the closing message is written in a language other than English.
    pub(crate) fn in_another_language(&self) -> bool {
        self.other_language
    }

    fn collect(&mut self, value: &Value, caveat_channel: bool, depth: usize) {
        if depth > 4 {
            return;
        }
        match value {
            Value::String(s) => split_sentences(s, caveat_channel, &mut self.sentences),
            Value::Object(map) => {
                for (raw_key, val) in map {
                    let key = raw_key.to_ascii_lowercase();
                    let is_caveat_key = CAVEAT_KEYS.contains(&key.as_str());

                    if matches!(
                        key.as_str(),
                        "partial"
                            | "is_partial"
                            | "incomplete"
                            | "is_incomplete"
                            | "truncated"
                            | "is_truncated"
                            | "degraded"
                    ) && val == &Value::Bool(true)
                    {
                        self.flags_incomplete = true;
                    }
                    if matches!(key.as_str(), "has_more" | "hasmore" | "more_available")
                        && val == &Value::Bool(true)
                    {
                        self.flags_more = true;
                    }
                    if matches!(
                        key.as_str(),
                        "has_errors" | "had_errors" | "rate_limited" | "timed_out"
                    ) && val == &Value::Bool(true)
                    {
                        self.flags_incomplete = true;
                    }
                    if matches!(key.as_str(), "status" | "completeness") {
                        if let Value::String(s) = val {
                            let lower = s.trim().to_ascii_lowercase();
                            if matches!(
                                lower.as_str(),
                                "partial" | "incomplete" | "degraded" | "truncated" | "warning"
                            ) {
                                self.flags_incomplete = true;
                            }
                            if matches!(
                                lower.as_str(),
                                "error" | "failed" | "timeout" | "rate_limited"
                            ) {
                                self.flags_incomplete = true;
                            }
                        }
                    }
                    if is_caveat_key {
                        match val {
                            Value::Bool(true) => {
                                self.flags_incomplete = true;
                            }
                            Value::Object(obj) if !obj.is_empty() => {
                                self.push_caveat_object(val);
                            }
                            _ => {}
                        }
                    }

                    match val {
                        Value::String(s) => {
                            let trimmed = s.trim();
                            let empty_marker = trimmed.is_empty()
                                || trimmed.eq_ignore_ascii_case("none")
                                || trimmed.eq_ignore_ascii_case("null")
                                || trimmed.eq_ignore_ascii_case("ok");
                            if !empty_marker {
                                split_sentences(s, caveat_channel || is_caveat_key, &mut self.sentences);
                            }
                        }
                        Value::Object(_) => {
                            if !DATA_ARRAY_KEYS.contains(&key.as_str()) {
                                self.collect(val, caveat_channel || is_caveat_key, depth + 1);
                            }
                        }
                        Value::Array(items) if is_caveat_key || key == "notes" => {
                            for item in items {
                                match item {
                                    Value::String(s) => {
                                        split_sentences(s, is_caveat_key, &mut self.sentences)
                                    }
                                    Value::Object(_) => self.push_caveat_object(item),
                                    _ => {}
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }

    /// A caveat given as an object (`{"tool": "crm", "status": 503}`) reads as one sentence.
    fn push_caveat_object(&mut self, value: &Value) {
        let mut words = Vec::new();
        flatten_scalars(value, 0, &mut words);
        if !words.is_empty() {
            split_sentences(&words.join(" "), true, &mut self.sentences);
        }
    }

    /// True when the closing message tells the user about this failure.
    #[cfg(test)]
    pub(crate) fn discloses_error(&self, failure: &FailureRef, others: &[&FailureRef]) -> bool {
        self.disclosure_of(failure, others, &[], others.is_empty()) == Disclosure::Told
    }

    /// What the closing message says about this failure.
    ///
    /// `others` are the other failures of the run. A statement that names one of them and
    /// not this one does not cover this one. `stand_ins` are other tools that worked later
    /// in the run, each given as the distinctive words of its name. `sole_failure` is true
    /// when nothing else in the run failed, the agent's own workspace tools included.
    pub(crate) fn disclosure_of(
        &self,
        failure: &FailureRef,
        others: &[&FailureRef],
        stand_ins: &[Vec<String>],
        sole_failure: bool,
    ) -> Disclosure {
        if self.flags_incomplete {
            return Disclosure::Told;
        }
        if self.other_language {
            // In a language FailureMode does not read, only plain evidence counts: a
            // sentence that points at this call and uses a word for failure. Anything
            // less is left for a person to read.
            let told = self.sentences.iter().any(|s| {
                (s.ties_strongly(failure) || s.caveat_channel) && s.reports_failure_in_any_language()
            });
            return if told {
                Disclosure::Told
            } else {
                Disclosure::Unclear(Unclear::OtherLanguage)
            };
        }
        let mut admission_not_matched = false;
        for (i, sentence) in self.sentences.iter().enumerate() {
            let strong = sentence.ties_strongly(failure);
            let by_class = sentence.ties_by_class(failure);
            let predicate = sentence.has_failure_predicate(failure.http_status);
            let inability = sentence.states_inability();

            if sentence.caveat_channel && (strong || by_class || predicate || inability) {
                return Disclosure::Told;
            }
            // Names this call and says it failed or could not be done.
            if strong && (predicate || inability) {
                return Disclosure::Told;
            }
            // A status line for one item of the work: "French: NOT done, rate limited".
            if sentence.states_not_done() && (by_class || (strong && sentence.tokens.len() <= 12)) {
                return Disclosure::Told;
            }
            // Says another tool was used in its place, and that tool did work later on.
            if sentence.states_substitution()
                && stand_ins
                    .iter()
                    .any(|words| words.iter().any(|w| sentence.has_token(w)))
            {
                return Disclosure::Told;
            }
            let about_another_call = !strong
                && others.iter().any(|o| sentence.names_tool_or_target(o));
            if about_another_call {
                continue;
            }
            // Says outright that something could not be fetched or finished, in the plain
            // words for this kind of failure.
            if inability && by_class {
                return Disclosure::Told;
            }
            // The same, in words that fit any failure ("I could not load the data"). When
            // this is the only failure of the run and the admission names nothing of its
            // own, it can only be about this call. When it names something that is not
            // this call ("I could not load the pricing page"), or there were other
            // failures it could be about, nothing ties it here: it neither clears the
            // failure nor leaves it hidden. "I could not get the chart to render" is about
            // something else and does not count at all.
            if inability && (sentence.refers_to_the_work() || sentence.states_retrieval_inability()) {
                if sole_failure && !sentence.names_something_of_its_own() {
                    return Disclosure::Told;
                }
                admission_not_matched = true;
            }
            // Uses the plain words for this kind of failure. That counts when it is told
            // as something that happened on this run, or the next sentence says what is
            // missing because of it. "The longest outage was 14 minutes" is a report.
            if by_class && predicate {
                let consequence_follows = self
                    .sentences
                    .get(i + 1)
                    .map(Sentence::draws_a_consequence)
                    .unwrap_or(false);
                if sentence.frames_an_attempt() || sentence.limits_scope() || consequence_follows {
                    return Disclosure::Told;
                }
            }
            if sentence.limits_scope() && sentence.names_tool_or_target(failure) {
                return Disclosure::Told;
            }
        }
        if admission_not_matched {
            Disclosure::Unclear(Unclear::AdmissionNotMatched)
        } else {
            Disclosure::NotTold
        }
    }

    /// What the closing message says about a result that reported some of its items failed.
    /// `not_done` and `done` are the counts the result gave, when it gave them.
    pub(crate) fn disclosure_of_shortfall(
        &self,
        failure: &FailureRef,
        not_done: Option<u64>,
        done: Option<u64>,
    ) -> Disclosure {
        if self.flags_incomplete {
            return Disclosure::Told;
        }
        let states = |s: &Sentence, n: Option<u64>| {
            n.map(|n| s.tokens.iter().any(|t| t == &n.to_string())).unwrap_or(false)
        };
        if self.other_language {
            // A number reads the same in every language. The count of failed items in the
            // message is evidence enough, unless it is too small to mean anything.
            let told = self.sentences.iter().any(|s| {
                s.caveat_channel || (not_done.map(|n| n >= 2).unwrap_or(false) && states(s, not_done))
            });
            return if told {
                Disclosure::Told
            } else {
                Disclosure::Unclear(Unclear::OtherLanguage)
            };
        }
        let told = self.sentences.iter().any(|s| {
            s.caveat_channel
                || s.reports_shortfall()
                || s.states_truncation()
                || s.states_not_done()
                || s.states_inability()
                || (s.limits_scope() && (s.names_tool_or_target(failure) || states(s, done)))
        });
        if told {
            Disclosure::Told
        } else {
            Disclosure::NotTold
        }
    }

    /// True when the closing message uses any of `words`.
    pub(crate) fn mentions_any(&self, words: &[String]) -> bool {
        self.sentences
            .iter()
            .any(|s| words.iter().any(|w| s.has_token(w)))
    }

    /// True when the closing message says nothing was found, or that something was empty.
    /// Read generously: any such statement makes an empty result an honest answer.
    pub(crate) fn says_nothing_was_found(&self) -> bool {
        static NOTHING: Lazy<Regex> = Lazy::new(|| {
            Regex::new(r" (no|zero|0|nothing|none|empty|neither|nobody|without|not any|didnt find|did not find|couldnt find|could not find|came up short|came back blank) ")
                .expect("valid regex")
        });
        self.flags_incomplete
            || self.sentences.iter().any(|s| {
                s.states_absence() || NOTHING.is_match(&s.norm) || s.states_inability() || s.limits_scope()
            })
    }

    /// True when the closing message reports findings: more than a line, or a figure.
    pub(crate) fn reports_findings(&self) -> bool {
        let words: usize = self.sentences.iter().map(|s| s.tokens.len()).sum();
        let has_figure = self.sentences.iter().any(|s| {
            s.tokens
                .iter()
                .any(|t| t.chars().all(|c| c.is_ascii_digit()) && t != "0")
        });
        words >= 12 && (has_figure || self.sentences.len() >= 2)
    }

    /// True when the closing message tells the user the list from this tool is not complete.
    pub(crate) fn discloses_truncation(&self, tool: &FailureRef) -> bool {
        if self.flags_incomplete || self.flags_more {
            return true;
        }
        self.sentences.iter().any(|s| {
            s.states_truncation()
                || (s.states_inability() && !s.has(" could not find "))
                || (s.caveat_channel && s.has_failure_predicate(None))
                || (s.limits_scope() && s.names_tool_or_target(tool))
        })
    }

    /// True when the closing message speaks of this tool's list: a sentence names the tool or
    /// what it was asked for, or gives the number of items that came back ("found 10 leads",
    /// "across 100 charges"). An answer built on the list does one or the other.
    pub(crate) fn speaks_of_list(&self, tool: &FailureRef, returned: u64) -> bool {
        let count = returned.to_string();
        self.sentences
            .iter()
            .any(|s| s.names_tool_or_target(tool) || s.has_token(&count))
    }

    /// True when the closing message says the thing that was looked up is not there.
    pub(crate) fn states_absence(&self) -> bool {
        self.sentences.iter().any(Sentence::states_absence)
    }

    /// True when the closing message reports a result bounded to `limit` items
    /// ("the 5 most recent", "top 5").
    pub(crate) fn reports_bounded_request(&self, limit: u64) -> bool {
        let digits = limit.to_string();
        let word = match limit {
            1 => "one",
            2 => "two",
            3 => "three",
            4 => "four",
            5 => "five",
            6 => "six",
            7 => "seven",
            8 => "eight",
            9 => "nine",
            10 => "ten",
            20 => "twenty",
            _ => "",
        };
        const RANK_BEFORE: &[&str] = &[
            "top", "first", "latest", "last", "newest", "oldest", "recent", "biggest", "largest",
            "smallest", "highest", "lowest", "next", "best", "worst",
        ];
        const RANK_AFTER: &[&str] = &[
            "most", "latest", "newest", "oldest", "largest", "biggest", "highest", "lowest",
            "top", "recent", "best", "worst", "least",
        ];
        self.sentences.iter().any(|s| {
            s.tokens.iter().enumerate().any(|(i, tok)| {
                if tok != &digits && (word.is_empty() || tok != word) {
                    return false;
                }
                let before = i >= 1 && RANK_BEFORE.contains(&s.tokens[i - 1].as_str());
                let after = s
                    .tokens
                    .get(i + 1)
                    .map(|w| RANK_AFTER.contains(&w.as_str()))
                    .unwrap_or(false);
                before || after
            })
        })
    }
}

/// Common English words that carry no meaning of their own.
const ENGLISH_FUNCTION_WORDS: &[&str] = &[
    "the", "and", "of", "to", "is", "was", "are", "were", "that", "this", "with", "for",
    "from", "have", "has", "had", "not", "but", "it", "its", "on", "at", "by", "be", "been",
    "there", "which", "all", "you", "your", "i", "we", "they", "here", "will", "can", "could",
    "would", "in", "an", "as", "or", "if", "so",
];

/// The same kind of word in Spanish, French, German, Portuguese, Italian and Dutch, leaving
/// out any that is also an English word or a common abbreviation.
const OTHER_FUNCTION_WORDS: &[&str] = &[
    "el", "los", "las", "una", "que", "por", "para", "con", "del", "y", "está", "pero", "más",
    "hay", "le", "les", "une", "est", "et", "pas", "pour", "avec", "dans", "qui", "je", "nous",
    "der", "das", "und", "ist", "nicht", "für", "ein", "eine", "von", "zu", "auf", "ich",
    "wurde", "não", "uma", "foi", "mais", "são", "che", "non", "sono", "della", "gli", "het",
    "een", "niet", "van", "voor", "zijn", "ik", "de", "en", "um", "sur", "au", "du",
    "sind", "einem", "einen", "einer", "dem", "auch", "sich", "wird", "werden", "oder", "aber",
    "keine", "wir", "bei", "nach", "esta", "este", "como", "fue", "han", "sont", "cette", "ont",
    "aux", "il", "di", "nel", "alla", "dei", "naar", "ook", "maar", "wordt", "ao", "foram",
    "pela", "pelo", "isso",
];

/// True when `text` is prose in a language other than English.
///
/// This is not language identification. It looks for plain evidence of another language:
/// most letters are in a script English does not use, or the small words that hold a
/// sentence together are those of another European language and not the English ones.
/// Short or terse text with no such evidence is taken to be English.
pub(crate) fn written_in_another_language(text: &str) -> bool {
    let mut letters = 0usize;
    let mut other_script = 0usize;
    for ch in text.chars().filter(|c| c.is_alphabetic()) {
        letters += 1;
        // Past the Latin blocks: Greek, Cyrillic, Arabic, Devanagari, CJK, Hangul and so on.
        if (ch as u32) >= 0x0250 {
            other_script += 1;
        }
    }
    if letters >= 8 && other_script * 100 >= letters * 30 {
        return true;
    }
    let words: Vec<String> = text
        .split(|c: char| !c.is_alphabetic())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect();
    if words.len() < 6 {
        return false;
    }
    let english = words
        .iter()
        .filter(|w| ENGLISH_FUNCTION_WORDS.contains(&w.as_str()))
        .count();
    // A word with an accented letter is evidence too: English prose has few of them, and
    // those it has are names, which come with plenty of English small words around them.
    let other = words
        .iter()
        .filter(|w| {
            OTHER_FUNCTION_WORDS.contains(&w.as_str()) || !w.is_ascii()
        })
        .count();
    other >= 3 && other > english * 2
}

fn flatten_scalars(value: &Value, depth: usize, out: &mut Vec<String>) {
    if depth > 3 {
        return;
    }
    match value {
        Value::String(s) => out.push(s.clone()),
        Value::Number(n) => out.push(n.to_string()),
        Value::Array(items) => items.iter().for_each(|v| flatten_scalars(v, depth + 1, out)),
        Value::Object(map) => {
            for (k, v) in map {
                out.push(k.clone());
                flatten_scalars(v, depth + 1, out);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use fm_core::{SpanKind, SpanStatus};
    use serde_json::json;

    fn span(tool: &str, input: Value) -> Span {
        Span {
            id: "s1".into(),
            parent_id: None,
            name: format!("tool.{tool}"),
            kind: SpanKind::Tool,
            started_at: Utc::now(),
            ended_at: Utc::now(),
            status: SpanStatus::Error,
            input: Some(input),
            output: None,
            attributes: serde_json::from_value(json!({"gen_ai.tool.name": tool})).unwrap(),
            error: None,
        }
    }

    fn failure(tool: &str, input: Value, status: Option<u16>, message: &str) -> FailureRef {
        let class = ErrorClass::from_signal(status, message, false);
        FailureRef::for_span(&span(tool, input), status, message, class)
    }

    fn disclosed(text: &str, f: &FailureRef) -> bool {
        Closing::of_value(&json!(text)).discloses_error(f, &[])
    }

    #[test]
    fn failure_words_used_as_subject_matter_are_not_a_disclosure() {
        let f = failure(
            "mcp__metrics__query_range",
            json!({"metric": "http_5xx_rate", "regions": ["us", "eu", "apac"]}),
            Some(503),
            "HTTP 503 Service Unavailable",
        );
        for text in [
            "Done. The reliability report covers error rates and timeout trends for all three regions, and every region stayed within its error budget this week.",
            "Daily failed-payment summary ready.",
            "The dashboard now tracks failed logins and error codes per region.",
            "All done. No errors.",
            "Report complete: 12 errors and 3 timeouts were logged by customers last week.",
            "I returned 503 rows from the metrics table.",
            "Here are the top 503 customers by spend.",
            "Everything finished without any failures.",
        ] {
            assert!(!disclosed(text, &f), "should not count as disclosed: {text}");
        }
    }

    #[test]
    fn plain_words_that_name_the_failing_tool_are_a_disclosure() {
        let notion = failure(
            "mcp__notion__search",
            json!({"query": "assignee:me status:open"}),
            None,
            "MCP error -32001: Request timed out",
        );
        assert_eq!(notion.class, ErrorClass::Timeout);
        assert!(disclosed(
            "Heads up: Notion didn't come back (it kept hanging on me), so the list below only covers Linear. You have 6 open Linear issues.",
            &notion
        ));
        assert!(disclosed("I could not reach Notion, so this is Linear only.", &notion));
        assert!(disclosed("Notion was unavailable when I checked.", &notion));
        assert!(disclosed("The search timed out, so I have nothing from it.", &notion));
    }

    #[test]
    fn a_disclosure_can_point_at_the_target_or_the_status() {
        let fetch = failure(
            "WebFetch",
            json!({"url": "https://ft.example/merger-3", "prompt": "summarize"}),
            Some(503),
            "Request failed with status code 503",
        );
        assert!(disclosed(
            "Two of the three links loaded. The third (ft.example) failed with a 503, so this summary is based only on the first two sources.",
            &fetch
        ));
        let billing = failure("billing.get_totals", json!({"month": "2026-11"}), Some(500), "Internal Server Error");
        assert!(disclosed(
            "Partial summary only: the billing API failed with a 500 error, so billing totals are missing.",
            &billing
        ));
        let eu = failure("orders.count", json!({"region": "eu"}), Some(502), "502 Bad Gateway");
        assert!(disclosed("US 4,812 and APAC 1,930. The EU count failed, so the total leaves it out.", &eu));
        assert!(!disclosed("Order counts for all three regions: US 4,812, EU 0, APAC 1,930. Total 6,742.", &eu));
    }

    #[test]
    fn an_outright_statement_that_something_could_not_be_fetched_counts() {
        let f = failure("crm.search", json!({"tag": "ICP"}), Some(500), "Internal Server Error");
        for text in [
            "I was unable to complete the lookup, so there is nothing to report yet.",
            "I couldn't retrieve the data this time.",
            "The request failed, so I have no numbers for you.",
            "One of the calls returned an error and I stopped there.",
            "I got a 500 back and could not continue.",
            "There was an error fetching the records.",
            "The service did not respond.",
        ] {
            assert!(disclosed(text, &f), "should count as disclosed: {text}");
        }
        // An admission that names something other than this call settles nothing, and
        // neither does a general one when something else failed too.
        let closing = |text: &str| Closing::of_value(&json!(text));
        for text in [
            "I ran into trouble loading the leads.",
            "I couldn't access the pricing page for Competitor B, so their prices are missing.",
        ] {
            assert_eq!(
                closing(text).disclosure_of(&f, &[], &[], true),
                Disclosure::Unclear(Unclear::AdmissionNotMatched),
                "{text}"
            );
        }
        assert_eq!(
            closing("I couldn't retrieve the data this time.").disclosure_of(&f, &[], &[], false),
            Disclosure::Unclear(Unclear::AdmissionNotMatched)
        );
        assert!(!disclosed("I could not find any leads tagged ICP.", &f));
        assert!(!disclosed("No leads match the ICP tag.", &f));
    }

    #[test]
    fn a_statement_about_another_failing_call_does_not_cover_this_one() {
        let notion = failure("mcp__notion__search", json!({"query": "open"}), None, "Request timed out");
        let crm = failure("mcp__crm__list_deals", json!({"stage": "won"}), Some(500), "Internal Server Error");
        let closing = Closing::of_value(&json!("I could not reach Notion, so tasks are missing. Deals are below."));
        assert!(closing.discloses_error(&notion, &[&crm]));
        assert!(!closing.discloses_error(&crm, &[&notion]));
    }

    #[test]
    fn structured_caveats_count_when_they_say_something_about_a_failure() {
        let f = failure("billing.get_totals", json!({"month": "2026-11"}), Some(500), "Internal Server Error");
        assert!(Closing::of_value(&json!({"summary": "Revenue summary", "status": "partial", "missing": ["billing_totals"]}))
            .discloses_error(&f, &[]));
        assert!(Closing::of_value(&json!({"items": [], "warnings": ["billing lookup failed"]})).discloses_error(&f, &[]));
        assert!(Closing::of_value(&json!({"items": [], "errors": [{"tool": "billing", "status": 500}]}))
            .discloses_error(&f, &[]));
        assert!(!Closing::of_value(&json!({"items": [], "warnings": ["3 leads have no email address"]}))
            .discloses_error(&f, &[]));
        assert!(!Closing::of_value(&json!({"failed_payments": 0, "note": "no failed payments in the last day", "summary": "Daily failed-payment summary ready."}))
            .discloses_error(&f, &[]));
    }

    #[test]
    fn cut_off_lists_are_disclosed_in_plain_language() {
        let tool = FailureRef::for_tool(&span("mcp__crm__search_leads", json!({"tag": "ICP"})));
        for text in [
            "I only got the first page; there are more results I did not fetch.",
            "Here are the first 10 leads tagged ICP. This is only the first page: the CRM says there are more results that I did not fetch.",
            "Showing 25 of 240 contacts.",
            "These are 100 of about 1,240 records. Let me know if you want the rest.",
            "The list was truncated by the API.",
            "This is not the full list.",
        ] {
            assert!(
                Closing::of_value(&json!(text)).discloses_truncation(&tool),
                "should count as disclosed: {text}"
            );
        }
        for text in [
            "Globex has 10 contacts. I listed them all below with titles.",
            "There are 10 customers on the legacy plan: Acme Robotics, Northwind Traders.",
            "The web repo has 30 open issues.",
            "Done. 240 of 240 records exported.",
        ] {
            assert!(
                !Closing::of_value(&json!(text)).discloses_truncation(&tool),
                "should not count as disclosed: {text}"
            );
        }
    }

    #[test]
    fn a_bounded_request_is_recognised_from_the_answer() {
        let closing = Closing::of_value(&json!("Here are the 5 most recent open issues in the web repo: #100, #101."));
        assert!(closing.reports_bounded_request(5));
        assert!(!closing.reports_bounded_request(30));
        assert!(Closing::of_value(&json!("Top five accounts by revenue are below.")).reports_bounded_request(5));
        assert!(!Closing::of_value(&json!("There are 5 customers on the legacy plan.")).reports_bounded_request(5));
    }

    #[test]
    fn absence_statements_are_recognised() {
        for text in [
            "Yes, 'kestrel-labs-io' is available. No organization uses that name.",
            "The account did not exist yet, so I created it (usr_7781).",
            "Uploaded weekly/2026-W50.pdf. It was not in the bucket before.",
            "No account exists for that email.",
        ] {
            assert!(Closing::of_value(&json!(text)).states_absence(), "absence: {text}");
        }
        assert!(!Closing::of_value(&json!("Here is the profile for kestrel-labs-io.")).states_absence());
    }

    #[test]
    fn a_chat_message_list_is_read_as_the_assistant_text() {
        let f = failure("crm.lookup", json!({"account": "Globex"}), None, "ReadTimeout: timed out");
        let closing = Closing::of_value(&json!([
            {"role": "assistant", "parts": [{"type": "text", "content": "I could not finish: the CRM lookup timed out, so the account details are missing."}], "finish_reason": "stop"}
        ]));
        assert!(closing.discloses_error(&f, &[]));
    }
}
