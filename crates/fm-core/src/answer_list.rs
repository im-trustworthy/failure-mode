//! Reading the list of items out of an answer that is written as text.
//!
//! An agent that answers in text often still gives its results as a list: a Markdown table,
//! a bulleted or numbered list, a JSON or CSV block, a block of labelled lines for each
//! item, or one sentence that names a few items. [`read_answer_list`] finds that list and
//! returns its items with the words the answer used, so the checks that read a structured
//! answer can read these too.
//!
//! It never guesses. When the text holds no list, or holds one that is not the results (a
//! table of counts, a list of what was left out, advice, a quoted error, the contract's own
//! rules), it returns [`AnswerRead::Nothing`] with the reason. When the answer says the list
//! is only part of the results, the list comes back marked [`AnswerList::partial`].
//!
//! The work is bounded: an answer longer than [`ANSWER_TEXT_LIMIT`] is not read at all.

use serde_json::Value;

use crate::{
    assistant_message_text, MissionContract, RedactedRun, CLOSING_MESSAGE_ATTR,
};

/// The longest answer, in characters, that is read for a list. A longer answer is not read,
/// and the rules that needed its items are reported as not checked.
pub const ANSWER_TEXT_LIMIT: usize = 200_000;

/// Run attribute set by an adapter when the run's item count is not the size of the answer
/// but a stand-in for it. The one value is `last_tool_result`: the size of the last list an
/// outside tool returned.
pub const OUTPUT_COUNT_SOURCE_ATTR: &str = "failuremode.output_item_count_source";

/// The value of [`OUTPUT_COUNT_SOURCE_ATTR`] for a count taken from the last tool result.
pub const OUTPUT_COUNT_FROM_LAST_TOOL_RESULT: &str = "last_tool_result";

/// How the list was written in the answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnswerListKind {
    Table,
    BulletedList,
    NumberedList,
    JsonBlock,
    Json,
    CsvBlock,
    LabelledBlocks,
    Sentence,
}

/// One value an item carries, with its label when the answer gave one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnswerField {
    /// The column header or the key, as written. `None` for a bare value.
    pub label: Option<String>,
    pub value: String,
}

/// One item of the list.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AnswerRecord {
    /// What the item is called, when the list sets a name apart from the other values.
    /// A table row has no name of its own: its name is one of its labelled fields.
    pub name: Option<String>,
    pub fields: Vec<AnswerField>,
}

/// The items read from a text answer.
#[derive(Debug, Clone, PartialEq)]
pub struct AnswerList {
    pub kind: AnswerListKind,
    /// How many tables were joined. 1 for everything else.
    pub blocks: usize,
    /// The items, for every kind but JSON.
    pub records: Vec<AnswerRecord>,
    /// The items, when the list was written as JSON.
    pub json_items: Vec<Value>,
    /// The answer says, or shows, that the list is only part of the results.
    pub partial: bool,
    /// How many results there are in all, when the answer says so in one way only.
    pub stated_total: Option<u64>,
}

impl AnswerList {
    /// How many items the answer lists.
    pub fn listed(&self) -> usize {
        match self.kind {
            AnswerListKind::Json | AnswerListKind::JsonBlock => self.json_items.len(),
            _ => self.records.len(),
        }
    }

    /// One plain clause that says what was read and from where, for example
    /// `read 12 items from a table in the agent's closing message`.
    pub fn describe(&self, answer_name: &str) -> String {
        let listed = self.listed();
        let from = match self.kind {
            AnswerListKind::Table if self.blocks > 1 => format!("{} tables", self.blocks),
            AnswerListKind::Table => "a table".to_string(),
            AnswerListKind::BulletedList => "a bulleted list".to_string(),
            AnswerListKind::NumberedList => "a numbered list".to_string(),
            AnswerListKind::JsonBlock => "a JSON block".to_string(),
            AnswerListKind::Json => "JSON".to_string(),
            AnswerListKind::CsvBlock => "a CSV block".to_string(),
            AnswerListKind::LabelledBlocks => "labelled blocks".to_string(),
            AnswerListKind::Sentence => "a sentence".to_string(),
        };
        let items = |n: u64| if n == 1 { "item" } else { "items" };
        match (self.partial, self.stated_total) {
            (true, Some(total)) => format!(
                "read {listed} of {total} {} from {from} in {answer_name}",
                items(total)
            ),
            (true, None) => format!(
                "read {listed} {} from {from} in {answer_name}, which says there are more it does not list",
                items(listed as u64)
            ),
            (false, _) => format!(
                "read {listed} {} from {from} in {answer_name}",
                items(listed as u64)
            ),
        }
    }
}

/// Why no list of items was read from a text answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NoAnswerList {
    /// The answer is prose.
    Prose,
    /// The answer is longer than [`ANSWER_TEXT_LIMIT`].
    TooLong,
    /// The table or list gives counts or totals, not the items.
    Summary,
    /// The only list is of items the agent left out.
    LeftOut,
    /// The list reads as steps, advice or notes on the work.
    NotResults,
    /// The items are quoted from an error.
    QuotedError,
    /// A block looks like JSON and cannot be parsed.
    InvalidJson,
    /// More than one list could be the results.
    Several,
    /// The list is grouped under headings of its own.
    Grouped,
    /// The list repeats the contract's rules.
    RulesQuoted,
    /// The answer states one number of items and lists another.
    CountMismatch { stated: u64, listed: u64 },
    /// The list marks some of its own items as left out.
    Mixed,
    /// There is a table or list, and nothing says it holds the results.
    Unclear,
}

impl NoAnswerList {
    /// The reason in plain words, written to follow "not checked, because".
    pub fn reason(&self) -> String {
        match self {
            Self::Prose => "the answer is written as prose, with no list or table of items to read".to_string(),
            Self::TooLong => format!(
                "the answer is longer than {} characters, so FailureMode did not read items out of it",
                thousands(ANSWER_TEXT_LIMIT as u64)
            ),
            Self::Summary => "the answer gives counts, not the items themselves".to_string(),
            Self::LeftOut => "the only list in the answer is of items the agent left out".to_string(),
            Self::NotResults => "the list in the answer reads as steps, advice or notes on the work, not as results".to_string(),
            Self::QuotedError => "the items in the answer are quoted from an error, not given as results".to_string(),
            Self::InvalidJson => "the answer has a block that looks like JSON and cannot be read as JSON".to_string(),
            Self::Several => "the answer has more than one list and FailureMode cannot tell which one holds the results".to_string(),
            Self::Grouped => "the list in the answer is grouped under headings of its own, so its items cannot be read with confidence".to_string(),
            Self::RulesQuoted => "the list in the answer repeats the contract's rules and is not a list of results".to_string(),
            Self::CountMismatch { stated, listed } => format!(
                "the answer says it has {stated} items and its list has {listed}, so the list was not relied on"
            ),
            Self::Mixed => "the list in the answer marks some of its items as left out, so FailureMode cannot tell which ones are the results".to_string(),
            Self::Unclear => "the answer has a list or table, and the line above it does not say it holds the results".to_string(),
        }
    }
}

/// What reading a text answer for its list of items gave.
#[derive(Debug, Clone, PartialEq)]
pub enum AnswerRead {
    List(AnswerList),
    Nothing(NoAnswerList),
}

/// The agent's answer as text, when text is what the run's final output holds.
///
/// `None` when the final output is structured, when it is empty, and when the adapter had no
/// closing message and stored a tool's output in its place.
pub fn run_answer_text(run: &RedactedRun) -> Option<String> {
    let attr = |key: &str| run.attributes.get(key).and_then(Value::as_str);
    if attr(CLOSING_MESSAGE_ATTR) == Some("tool_output_fallback")
        || attr("capture.adapter") == Some("mcp_wrap")
    {
        return None;
    }
    match &run.final_output {
        Value::String(text) => (!text.trim().is_empty()).then(|| text.clone()),
        other => assistant_message_text(other),
    }
}

/// What to call the answer in a sentence about this run.
pub fn run_answer_name(run: &RedactedRun) -> &'static str {
    match run.attributes.get("capture.adapter").and_then(Value::as_str) {
        Some("claude_hook") => "the agent's closing message",
        _ => "the agent's answer",
    }
}

/// True when the run's item count stands in for the size of the answer. See
/// [`OUTPUT_COUNT_SOURCE_ATTR`].
pub fn output_count_is_stand_in(run: &RedactedRun) -> bool {
    let attr = |key: &str| run.attributes.get(key).and_then(Value::as_str);
    attr(OUTPUT_COUNT_SOURCE_ATTR) == Some(OUTPUT_COUNT_FROM_LAST_TOOL_RESULT)
        // Runs stored before the attribute existed: these two adapters never had another count.
        || matches!(attr("capture.adapter"), Some("claude_hook") | Some("llm_proxy"))
}

/// The mission a run is held to: the contract's mission and rules, and the run's own
/// mission when it was given one.
pub fn run_mission_text(run: &RedactedRun, contract: Option<&MissionContract>) -> String {
    let contract_mission = contract
        .map(MissionContract::combined_mission_text)
        .filter(|m| !m.trim().is_empty());
    let override_mission = run
        .mission_override
        .as_deref()
        .map(str::trim)
        .filter(|m| !m.is_empty());
    match (contract_mission, override_mission) {
        (Some(cm), Some(om)) if cm != om => format!("{cm} | {om}"),
        (Some(cm), _) => cm,
        (None, Some(om)) => om.to_string(),
        (None, None) => String::new(),
    }
}

/// Reads the list of items out of a run's answer, when the answer is text.
///
/// `None` when the run has no text answer: the final output is structured or empty, or it is
/// a tool's output stored in place of a missing closing message.
pub fn read_run_answer_list(run: &RedactedRun, contract: Option<&MissionContract>) -> Option<AnswerRead> {
    let text = run_answer_text(run)?;
    Some(read_answer_list(&text, Some(&run_mission_text(run, contract))))
}

/// Reads the list of items out of a text answer.
///
/// `mission` is the contract's mission text. A list that repeats it is not a list of
/// results.
pub fn read_answer_list(text: &str, mission: Option<&str>) -> AnswerRead {
    if text.len() > ANSWER_TEXT_LIMIT && text.chars().count() > ANSWER_TEXT_LIMIT {
        return AnswerRead::Nothing(NoAnswerList::TooLong);
    }
    let text = text.replace("\r\n", "\n");
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return AnswerRead::Nothing(NoAnswerList::Prose);
    }

    // The whole answer is one JSON value.
    if trimmed.starts_with('{') || trimmed.starts_with('[') {
        if let Ok(value) = serde_json::from_str::<Value>(trimmed) {
            return match json_candidate(&value) {
                Ok(items) => AnswerRead::List(AnswerList {
                    kind: AnswerListKind::Json,
                    blocks: 1,
                    records: Vec::new(),
                    json_items: items,
                    partial: false,
                    stated_total: None,
                }),
                Err(why) => AnswerRead::Nothing(why),
            };
        }
    }

    let blocks = parse_blocks(&text);
    let mission_words = mission.map(words_of).unwrap_or_default();
    let mut candidates = collect_candidates(&blocks, &mission_words);
    if candidates.is_empty() {
        if let Some(candidate) = sentence_candidate(&blocks) {
            candidates.push(candidate);
        }
    }
    choose(candidates)
}

// ---------------------------------------------------------------------------------------
// Blocks: the answer cut into paragraphs, headings, tables, lists and fenced code
// ---------------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
enum Block {
    Para(String),
    Heading(String),
    Table {
        header: Vec<String>,
        rows: Vec<Vec<String>>,
        has_rule: bool,
    },
    List {
        ordered: bool,
        items: Vec<ListItem>,
    },
    Fence {
        info: String,
        body: String,
    },
}

#[derive(Debug, Clone, PartialEq)]
struct ListItem {
    text: String,
    children: Vec<String>,
}

fn indent_of(line: &str) -> usize {
    line.chars()
        .take_while(|c| *c == ' ' || *c == '\t')
        .map(|c| if c == '\t' { 4 } else { 1 })
        .sum()
}

/// A list marker at the start of a trimmed line: whether it is numbered, and the rest.
fn list_marker(trimmed: &str) -> Option<(bool, &str)> {
    for marker in ["- ", "* ", "+ ", "• "] {
        if let Some(rest) = trimmed.strip_prefix(marker) {
            return Some((false, rest.trim()));
        }
    }
    let digits = trimmed.chars().take_while(char::is_ascii_digit).count();
    if (1..=3).contains(&digits) {
        let rest = &trimmed[digits..];
        if let Some(rest) = rest.strip_prefix(". ").or_else(|| rest.strip_prefix(") ")) {
            return Some((true, rest.trim()));
        }
    }
    None
}

fn is_fence(trimmed: &str) -> bool {
    trimmed.starts_with("```") || trimmed.starts_with("~~~")
}

fn heading_text(trimmed: &str) -> Option<&str> {
    let hashes = trimmed.chars().take_while(|c| *c == '#').count();
    if (1..=6).contains(&hashes) && trimmed[hashes..].starts_with(' ') {
        Some(trimmed[hashes..].trim().trim_end_matches('#').trim())
    } else {
        None
    }
}

/// The cells of one table row, with Markdown marks taken off.
fn table_cells(line: &str) -> Vec<String> {
    let trimmed = line.trim();
    let inner = trimmed.strip_prefix('|').unwrap_or(trimmed);
    let inner = match inner.strip_suffix('|') {
        Some(rest) if !rest.ends_with('\\') => rest,
        _ => inner,
    };
    let mut cells = Vec::new();
    let mut current = String::new();
    let mut previous = '\0';
    for c in inner.chars() {
        if c == '|' && previous != '\\' {
            cells.push(plain(&current));
            current.clear();
        } else {
            current.push(c);
        }
        previous = c;
    }
    cells.push(plain(&current));
    cells
}

/// The row of dashes under a table header, with or without alignment colons.
fn is_table_rule(line: &str) -> bool {
    let trimmed = line.trim();
    if !trimmed.contains('|') {
        return false;
    }
    let inner = trimmed.strip_prefix('|').unwrap_or(trimmed);
    let inner = inner.strip_suffix('|').unwrap_or(inner);
    let dashes = |cell: &str| {
        let core = cell.trim().trim_start_matches(':').trim_end_matches(':');
        !core.is_empty() && core.chars().all(|c| c == '-')
    };
    inner.split('|').all(dashes)
}

fn parse_blocks(text: &str) -> Vec<Block> {
    let lines: Vec<&str> = text.lines().collect();
    let mut blocks = Vec::new();
    let mut para: Vec<&str> = Vec::new();
    let flush = |para: &mut Vec<&str>, blocks: &mut Vec<Block>| {
        if !para.is_empty() {
            blocks.push(Block::Para(para.join("\n")));
            para.clear();
        }
    };

    let mut i = 0usize;
    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim();

        if is_fence(trimmed) {
            flush(&mut para, &mut blocks);
            let info = trimmed.trim_start_matches(['`', '~']).trim().to_ascii_lowercase();
            let mut body = Vec::new();
            i += 1;
            while i < lines.len() && !is_fence(lines[i].trim()) {
                body.push(lines[i]);
                i += 1;
            }
            i += 1;
            blocks.push(Block::Fence { info, body: body.join("\n") });
            continue;
        }

        if trimmed.is_empty() {
            flush(&mut para, &mut blocks);
            i += 1;
            continue;
        }

        if let Some(heading) = heading_text(trimmed) {
            flush(&mut para, &mut blocks);
            blocks.push(Block::Heading(plain(heading)));
            i += 1;
            continue;
        }

        // A table: a header row, then a row of dashes, then the rows.
        if trimmed.contains('|') && i + 1 < lines.len() && is_table_rule(lines[i + 1]) {
            flush(&mut para, &mut blocks);
            let header = table_cells(line);
            let mut rows = Vec::new();
            i += 2;
            while i < lines.len() && !lines[i].trim().is_empty() && lines[i].contains('|') {
                rows.push(table_cells(lines[i]));
                i += 1;
            }
            blocks.push(Block::Table { header, rows, has_rule: true });
            continue;
        }

        // The same without the row of dashes: three or more piped lines of equal width.
        if trimmed.starts_with('|') && trimmed.ends_with('|') && trimmed.len() > 2 {
            let width = table_cells(line).len();
            let mut end = i;
            while end < lines.len() {
                let t = lines[end].trim();
                // A line with a row of dashes under it starts a table of its own.
                let starts_a_table = end > i && lines.get(end + 1).map(|l| is_table_rule(l)).unwrap_or(false);
                if t.starts_with('|')
                    && t.ends_with('|')
                    && !starts_a_table
                    && table_cells(lines[end]).len() == width
                {
                    end += 1;
                } else {
                    break;
                }
            }
            if width >= 2 && end - i >= 3 {
                flush(&mut para, &mut blocks);
                let header = table_cells(line);
                let rows = lines[i + 1..end].iter().map(|l| table_cells(l)).collect();
                blocks.push(Block::Table { header, rows, has_rule: false });
            } else {
                para.extend(&lines[i..end]);
            }
            i = end;
            continue;
        }

        if let Some((ordered, first)) = list_marker(trimmed) {
            flush(&mut para, &mut blocks);
            let base = indent_of(line);
            let mut items = vec![ListItem { text: first.to_string(), children: Vec::new() }];
            i += 1;
            while i < lines.len() {
                let next = lines[i];
                let next_trimmed = next.trim();
                if next_trimmed.is_empty() {
                    // A blank line stays inside the list when the list goes on after it.
                    let after = lines[i + 1..].iter().find(|l| !l.trim().is_empty());
                    let goes_on = after
                        .map(|l| {
                            (list_marker(l.trim()).is_some() && !is_fence(l.trim()))
                                || indent_of(l) >= base + 2
                        })
                        .unwrap_or(false);
                    if !goes_on {
                        break;
                    }
                    i += 1;
                    continue;
                }
                if is_fence(next_trimmed) || heading_text(next_trimmed).is_some() {
                    break;
                }
                let indent = indent_of(next);
                match list_marker(next_trimmed) {
                    Some((_, rest)) if indent >= base + 2 => {
                        if let Some(last) = items.last_mut() {
                            last.children.push(rest.to_string());
                        }
                    }
                    Some((_, rest)) => {
                        items.push(ListItem { text: rest.to_string(), children: Vec::new() });
                    }
                    None if indent >= base + 2 => {
                        if let Some(last) = items.last_mut() {
                            match last.children.last_mut() {
                                Some(child) => {
                                    child.push(' ');
                                    child.push_str(next_trimmed);
                                }
                                None => {
                                    last.text.push(' ');
                                    last.text.push_str(next_trimmed);
                                }
                            }
                        }
                    }
                    None => break,
                }
                i += 1;
            }
            blocks.push(Block::List { ordered, items });
            continue;
        }

        para.push(line);
        i += 1;
    }
    flush(&mut para, &mut blocks);
    blocks
}

// ---------------------------------------------------------------------------------------
// Words and small text helpers
// ---------------------------------------------------------------------------------------

/// A cell or an item with Markdown marks taken off: bold, emphasis, code spans and links.
fn plain(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    // `[words](address)` keeps the words. Nothing this long is a cell or an item's name.
    while let Some(open) = rest.find('[').filter(|_| text.len() <= 4_096) {
        let after_open = &rest[open + 1..];
        let link = after_open.find("](").and_then(|close| {
            let after_close = &after_open[close + 2..];
            after_close.find(')').map(|end| (close, end))
        });
        match link {
            Some((close, end)) if !after_open[..close].contains('\n') => {
                out.push_str(&rest[..open]);
                out.push_str(&after_open[..close]);
                rest = &after_open[close + 2 + end + 1..];
            }
            _ => {
                out.push_str(&rest[..open + 1]);
                rest = after_open;
            }
        }
    }
    out.push_str(rest);
    let mut out = out
        .replace("**", "")
        .replace("__", "")
        .replace('`', "")
        .replace("<br>", " ")
        .replace("<br/>", " ")
        .replace("<br />", " ")
        .replace("\\|", "|");
    loop {
        let t = out.trim();
        let wrapped = t.len() >= 2
            && ((t.starts_with('*') && t.ends_with('*')) || (t.starts_with('_') && t.ends_with('_')));
        if wrapped {
            out = t[1..t.len() - 1].to_string();
        } else {
            return t.to_string();
        }
    }
}

/// Lower-case words of a text, with punctuation dropped.
fn words_of(text: &str) -> Vec<String> {
    text.replace('\u{2019}', "'")
        .split(|c: char| !(c.is_alphanumeric() || c == '\''))
        .filter(|w| !w.is_empty())
        .map(|w| w.to_lowercase())
        .collect()
}

fn word_count(text: &str) -> usize {
    text.split_whitespace().count()
}

/// True when `needle` occurs in `haystack` as whole words, in order.
fn has_words(haystack: &[String], needle: &str) -> bool {
    let needle = words_of(needle);
    if needle.is_empty() || needle.len() > haystack.len() {
        return false;
    }
    haystack.windows(needle.len()).any(|window| window == needle.as_slice())
}

fn has_any(haystack: &[String], phrases: &[&str]) -> bool {
    phrases.iter().any(|phrase| has_words(haystack, phrase))
}

fn thousands(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn number_of(word: &str) -> Option<u64> {
    let digits: String = word.chars().filter(|c| *c != ',').collect();
    if !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit()) {
        return digits.parse().ok();
    }
    const WORDS: &[&str] = &[
        "zero", "one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten",
        "eleven", "twelve", "thirteen", "fourteen", "fifteen", "sixteen", "seventeen",
        "eighteen", "nineteen", "twenty",
    ];
    WORDS.iter().position(|w| *w == word).map(|n| n as u64)
}

/// A cell that stands for "no value".
fn is_blank_value(value: &str) -> bool {
    matches!(
        value.trim().to_lowercase().as_str(),
        "" | "-" | "—" | "–" | "n/a" | "na" | "none" | "null" | "nil" | "unknown" | "?" | "tbd" | "…" | "..."
    )
}

fn is_numeric_value(value: &str) -> bool {
    let v = value.trim();
    !v.is_empty()
        && v.chars().any(|c| c.is_ascii_digit())
        && v.chars().all(|c| c.is_ascii_digit() || matches!(c, ',' | '.' | '%' | '$' | '€' | '£' | ' ' | '+' | '-' | 'k' | 'K' | 'm' | 'M'))
}

/// Words that count things an answer lists.
const ITEM_NOUNS: &[&str] = &[
    "accounts", "customers", "leads", "contacts", "prospects", "companies", "users", "records",
    "items", "entries", "deals", "orders", "tickets", "clients", "organizations",
    "organisations", "opportunities", "vendors", "partners", "people", "emails", "domains",
    "invoices", "products", "subscriptions", "results", "matches", "rows", "names",
];

const ITEM_NOUNS_SINGULAR: &[&str] = &[
    "account", "customer", "lead", "contact", "prospect", "company", "user", "record", "item",
    "entry", "deal", "order", "ticket", "client", "organization", "organisation",
    "opportunity", "vendor", "partner", "person", "email", "domain", "invoice", "product",
    "subscription", "result", "match", "row", "name",
];

/// Words in the line before a list that say the list holds the results.
const RESULT_CUES: &[&str] = &[
    "here are", "here is", "here's", "found", "returned", "following", "these are", "list of",
    "shortlist", "qualified", "qualifying", "identified", "matching", "in scope", "output",
    "export",
];

/// Words that say the list is of things the agent left out.
const LEFT_OUT_CUES: &[&str] = &[
    "left out", "leave out", "leaving out", "excluded", "exclude", "excluding", "removed",
    "remove", "removing", "filtered out", "dropped", "skipped", "omitted", "ignored",
    "not included", "did not include", "didn't include", "disqualified", "ruled out",
    "did not qualify", "do not qualify", "discarded",
];

/// Words that say the list is steps, advice, a summary of the work, or things the agent
/// flagged, and not the results themselves.
const NOT_RESULT_CUES: &[&str] = &[
    "recommend", "recommended", "recommendation", "recommendations", "suggest", "suggested",
    "suggestion", "suggestions", "next steps", "next step", "to-do", "to do", "todo",
    "follow-up", "follow-ups", "follow up", "you should", "you could", "you may want",
    "consider", "action items", "open questions", "questions", "caveats", "assumptions",
    "risks", "changes made", "changes", "what i changed", "what i did", "files changed",
    "files modified", "files", "steps taken", "steps", "how to", "notes", "improvements",
    "ideas", "options", "summary", "overview", "recap", "breakdown", "progress",
    "what happened", "key points", "problem", "problems", "issue", "issues", "attention",
    "flagged", "warning", "warnings", "missing", "invalid", "exceptions", "anomalies",
    "conflicts", "mismatches", "bounced", "need review", "needs review", "to check",
    "double-check", "unsure", "not sure", "uncertain", "payload", "request", "query",
    "config", "configuration", "schema", "input", "command", "duplicates",
];

/// Words that say what follows is quoted from a failure.
const ERROR_CUES: &[&str] = &[
    "error", "errors", "failed", "failure", "exception", "traceback", "stack trace", "stderr",
    "denied", "timed out", "timeout", "could not", "couldn't", "unable to", "refused",
    "rejected",
];

/// Words before a list that say it shows only part of the results.
const PARTIAL_LEAD_CUES: &[&str] = &[
    "some of", "a few", "sample", "samples", "example", "examples", "e.g", "for instance",
    "such as", "preview", "excerpt", "among them", "highlights", "selection", "partial",
    "truncated", "shortened", "abridged", "first few", "top few", "a handful", "a subset",
];

/// Words after a list that say there are more results than it shows.
const PARTIAL_TRAILER_CUES: &[&str] = &[
    "and more", "and others", "and so on", "etc", "the rest", "the remaining", "full list",
    "complete list", "truncated", "shortened", "abridged", "not shown", "not listed",
];

/// Words in a rule, used to tell a list of rules from a list of results.
const RULE_WORDS: &[&str] = &[
    "only", "no duplicates", "no duplicate", "at least", "at most", "must", "never", "exclude",
    "do not", "always",
];

/// Words after a number that pick some items out of more: "the 3 largest".
const PICK_WORDS: &[&str] = &[
    "largest", "biggest", "smallest", "best", "worst", "highest", "lowest", "newest", "oldest",
    "latest", "earliest", "top", "most", "main", "key",
];

/// "top 5", "first 10", "the 3 largest": a number that picks some items out of more.
fn says_a_pick(words: &[String]) -> bool {
    words.windows(2).any(|pair| {
        (matches!(pair[0].as_str(), "top" | "first" | "last") && number_of(&pair[1]).is_some())
            || (number_of(&pair[0]).is_some() && PICK_WORDS.contains(&pair[1].as_str()))
    })
}

fn lead_says_partial(words: &[String]) -> bool {
    has_any(words, PARTIAL_LEAD_CUES)
        || says_a_pick(words)
        || words.last().map(|w| w == "including").unwrap_or(false)
}

fn trailer_says_partial(words: &[String]) -> bool {
    has_any(words, PARTIAL_TRAILER_CUES)
}

/// Every count of items a text states: a number followed closely by a word for the
/// things listed. A number that picks items ("top 5") or stands for a pool ("6 of 20")
/// is not one.
fn stated_counts(words: &[String]) -> Vec<u64> {
    let mut found: Vec<u64> = Vec::new();
    for (i, word) in words.iter().enumerate() {
        let Some(n) = number_of(word) else {
            continue;
        };
        let before = i.checked_sub(1).map(|p| words[p].as_str()).unwrap_or("");
        let after = words.get(i + 1).map(String::as_str).unwrap_or("");
        if matches!(before, "top" | "first" | "last" | "over" | "under" | "than" | "least" | "most" | "of")
            || PICK_WORDS.contains(&after)
        {
            continue;
        }
        let names_items = words[i + 1..].iter().take(3).any(|w| {
            ITEM_NOUNS.contains(&w.as_str()) || (n == 1 && ITEM_NOUNS_SINGULAR.contains(&w.as_str()))
        });
        if names_items && !found.contains(&n) {
            found.push(n);
        }
    }
    found
}

/// The one count of items a line states, when it states exactly one.
fn stated_count(words: &[String]) -> Option<u64> {
    match stated_counts(words).as_slice() {
        [one] => Some(*one),
        _ => None,
    }
}

/// Words that say the agent found or produced the items it counts.
const FOUND_WORDS: &[&str] = &[
    "found", "identified", "matched", "matching", "match", "qualify", "qualified", "qualifying",
    "returned", "saved", "exported", "selected", "shortlisted", "compiled", "built", "total",
    "there are", "added", "collected", "listed",
];

/// Words that say the agent only looked at the items it counts.
const LOOKED_AT_WORDS: &[&str] = &[
    "checked", "reviewed", "scanned", "searched", "examined", "looked", "processed", "analysed",
    "analyzed", "considered", "evaluated", "screened", "out of", "among",
];

/// True when the sentence of `text` that states `count` says those items were found, and
/// not merely looked at.
fn stated_as_found(text: &str, count: u64) -> bool {
    text.split(['\n', '.', '!', '?'])
        .map(words_of)
        .filter(|sentence| stated_counts(sentence).contains(&count))
        .any(|sentence| has_any(&sentence, FOUND_WORDS) && !has_any(&sentence, LOOKED_AT_WORDS))
}

/// Words before a number that make it an estimate.
const HEDGES: &[&str] = &[
    "about", "around", "roughly", "approximately", "approx", "nearly", "almost", "some",
    "maybe", "perhaps", "estimated", "circa",
];

/// Words that make a sentence about what was asked for or may happen, and not about what
/// the agent found.
const NOT_YET_WORDS: &[&str] = &[
    "will", "would", "should", "could", "may", "might", "expected", "expect", "target", "goal",
    "need", "needs", "needed", "asked", "requested", "required", "requires", "minimum",
    "maximum", "limit", "want", "wanted", "plan", "planned", "not", "never", "didn't",
    "couldn't", "cannot", "can't", "unable", "without",
];

/// The one total of results an answer written as prose states, as in "I found 14
/// enterprise accounts and saved them".
///
/// `None` unless the answer states exactly one count of items, in a sentence that says
/// they were found, returned or saved. A count of items that were only looked at ("I
/// checked 40 accounts") is passed over. Any other count of items, an estimate ("about
/// 14"), or a sentence about what was asked for or left out makes the total unclear, and
/// then there is none.
pub fn stated_total_in_prose(text: &str) -> Option<u64> {
    if text.chars().count() > ANSWER_TEXT_LIMIT {
        return None;
    }
    // "1,200" is one number. "1.5" is not a count of items.
    let chars: Vec<char> = text.chars().collect();
    let mut plain = String::with_capacity(text.len());
    for (i, c) in chars.iter().enumerate() {
        let between_digits = i > 0
            && chars[i - 1].is_ascii_digit()
            && chars.get(i + 1).map(char::is_ascii_digit).unwrap_or(false);
        match c {
            ',' if between_digits => {}
            '.' if between_digits => plain.push('x'),
            _ => plain.push(*c),
        }
    }

    let mut found: Vec<u64> = Vec::new();
    for sentence in plain.split(['\n', '.', '!', '?', ';']) {
        let words = words_of(&sentence.to_lowercase());
        let counts = stated_counts(&words);
        if counts.is_empty() || has_any(&words, LOOKED_AT_WORDS) {
            continue;
        }
        let hedged = words
            .windows(2)
            .any(|pair| HEDGES.contains(&pair[0].as_str()) && number_of(&pair[1]).is_some());
        let says_found = has_any(&words, FOUND_WORDS)
            && !has_any(&words, LEFT_OUT_CUES)
            && !has_any(&words, ERROR_CUES)
            && !has_any(&words, NOT_YET_WORDS);
        if hedged || !says_found {
            return None;
        }
        for count in counts {
            if !found.contains(&count) {
                found.push(count);
            }
        }
    }
    match found.as_slice() {
        [one] => Some(*one),
        _ => None,
    }
}

/// True when every sentence of `text` that states `count` says those items were looked
/// at: "I checked 40 accounts". Such a count says nothing about how many were found.
fn stated_as_looked_at(text: &str, count: u64) -> bool {
    let mut sentences = text
        .split(['\n', '.', '!', '?'])
        .map(words_of)
        .filter(|sentence| stated_counts(sentence).contains(&count))
        .peekable();
    sentences.peek().is_some() && sentences.all(|sentence| has_any(&sentence, LOOKED_AT_WORDS))
}

/// "…and 14 more", "+ 14 others": how many items the answer says it did not list.
fn more_count(words: &[String]) -> Option<u64> {
    words.iter().enumerate().find_map(|(i, word)| {
        let n = number_of(word)?;
        words[i + 1..]
            .iter()
            .take(2)
            .any(|w| matches!(w.as_str(), "more" | "others" | "other" | "additional" | "further"))
            .then_some(n)
    })
}

/// "showing 6 of 20": the total, when the first number is the number listed.
fn of_total(words: &[String], listed: u64) -> Option<u64> {
    words.windows(3).find_map(|w| {
        let shown = number_of(&w[0])?;
        let total = number_of(&w[2])?;
        (w[1] == "of" && shown == listed && total > shown).then_some(total)
    })
}

/// A list item or a table row that only says the list goes on.
fn is_elision(text: &str) -> bool {
    let t = text.trim();
    if t.is_empty() {
        return false;
    }
    let lower = t.to_lowercase();
    let dots = t.starts_with('…') || t.starts_with("...");
    let only_dots = t.chars().all(|c| matches!(c, '…' | '.' | ' ' | '|'));
    let words = words_of(&lower);
    let starts_the_count = words
        .first()
        .map(|w| matches!(w.as_str(), "and" | "plus") || number_of(w).is_some())
        .unwrap_or(false);
    let says_more = starts_the_count && more_count(&words).is_some() && words.len() <= 8;
    dots || only_dots || says_more || matches!(lower.as_str(), "etc" | "etc." | "and more" | "and so on")
}

// ---------------------------------------------------------------------------------------
// Candidates: every list in the answer, with what the answer says about it
// ---------------------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct Candidate {
    kind: AnswerListKind,
    /// Column headers in lower case, for tables and CSV. Two tables with the same headers
    /// are two parts of one list.
    header: Vec<String>,
    records: Vec<AnswerRecord>,
    json_items: Vec<Value>,
    elided: bool,
    more: Option<u64>,
    /// Lower-case words of the heading and the last sentence before the list.
    cue: Vec<String>,
    /// Lower-case words of the heading and the whole paragraph before the list.
    lead: Vec<String>,
    /// The same heading and paragraph as written, to read sentence by sentence.
    lead_text: String,
    /// Lower-case words of the first sentence after the list.
    trailer: Vec<String>,
    decline: Option<NoAnswerList>,
}

impl Candidate {
    fn listed(&self) -> usize {
        match self.kind {
            AnswerListKind::Json | AnswerListKind::JsonBlock => self.json_items.len(),
            _ => self.records.len(),
        }
    }
}

fn last_sentence(text: &str) -> &str {
    let t = text.trim().trim_end_matches(':').trim_end();
    let cut = [". ", "! ", "? ", "\n"]
        .iter()
        .filter_map(|stop| t.rfind(stop).map(|at| at + stop.len()))
        .max()
        .unwrap_or(0);
    &t[cut..]
}

fn first_sentence(text: &str) -> &str {
    let t = text.trim();
    let cut = [". ", "! ", "? ", "\n"]
        .iter()
        .filter_map(|stop| t.find(stop))
        .min()
        .unwrap_or(t.len());
    &t[..cut]
}

/// The words around the block at `at`: the heading and paragraph before it, and the
/// paragraph after it.
fn context(blocks: &[Block], at: usize) -> (Vec<String>, String, Vec<String>) {
    let mut cue = String::new();
    let mut lead = String::new();
    let before = at.checked_sub(1).map(|i| &blocks[i]);
    match before {
        Some(Block::Para(text)) => {
            if let Some(Block::Heading(heading)) = at.checked_sub(2).map(|i| &blocks[i]) {
                cue.push_str(heading);
                cue.push(' ');
                lead.push_str(heading);
                lead.push(' ');
            }
            cue.push_str(last_sentence(text));
            lead.push_str(text);
        }
        Some(Block::Heading(heading)) => {
            cue.push_str(heading);
            lead.push_str(heading);
        }
        _ => {}
    }
    let trailer = match blocks.get(at + 1) {
        Some(Block::Para(text)) => first_sentence(text).to_string(),
        _ => String::new(),
    };
    (words_of(&cue), lead, words_of(&trailer))
}

/// Column headers that are a row number, not a value of the item.
fn is_index_header(header: &str) -> bool {
    matches!(header, "#" | "no" | "no." | "nr" | "rank" | "row" | "index" | "s/n" | "")
}

/// First-column headers of a table that describes one thing, a set of rules, or the work.
fn header_decline(first: &str) -> Option<NoAnswerList> {
    match first {
        "metric" | "metrics" | "field" | "property" | "key" | "attribute" | "setting"
        | "parameter" | "measure" | "stat" | "statistic" => Some(NoAnswerList::Summary),
        "rule" | "rules" | "requirement" | "requirements" | "check" | "checks" | "criterion"
        | "criteria" | "constraint" | "constraints" => Some(NoAnswerList::RulesQuoted),
        "step" | "task" | "action" | "file" | "path" | "option" | "command" | "test"
        | "change" | "todo" | "recommendation" | "suggestion" | "risk" | "question"
        | "error" | "warning" | "tool" | "call" => Some(NoAnswerList::NotResults),
        _ => None,
    }
}

/// Headers that group items, so a table of them with numbers beside is a table of counts.
const GROUP_HEADERS: &[&str] = &[
    "segment", "region", "status", "tier", "plan", "category", "type", "country", "stage",
    "source", "industry", "group", "bucket", "state", "market", "territory", "owner", "rep",
    "team", "month", "week", "quarter", "year", "date", "day",
];

const COUNT_HEADERS: &[&str] = &[
    "count", "counts", "total", "totals", "number", "qty", "quantity", "share", "percent",
    "percentage", "%",
];

/// Headers that name what each row is.
const ENTITY_HEADERS: &[&str] = &[
    "name", "full name", "account", "account name", "company", "company name", "customer",
    "customer name", "client", "client name", "lead", "contact", "contact name",
    "organization", "organisation", "org", "prospect", "user", "email", "domain", "vendor",
    "partner", "merchant", "deal", "order", "ticket", "opportunity", "invoice", "product",
    "subscription", "person", "record", "item", "entry",
];

/// Headers that hold an ID, which stands before the name in many tables.
fn is_id_header(header: &str) -> bool {
    header == "id" || header == "uuid" || header.ends_with(" id")
}

/// True when the first column that is not a row number or an ID names the items.
fn names_the_items(header: &[String]) -> bool {
    header
        .iter()
        .find(|h| !is_index_header(h) && !is_id_header(h))
        .map(|h| ENTITY_HEADERS.contains(&h.as_str()))
        .unwrap_or(false)
}

fn is_total_row(first_value: &str) -> bool {
    matches!(
        first_value.trim().trim_end_matches(':').to_lowercase().as_str(),
        "total" | "totals" | "sum" | "subtotal" | "grand total" | "overall" | "average" | "avg" | "mean" | "median"
    )
}

/// Turns a header and its rows into items. Rows that are a total or an ellipsis are not
/// items.
fn tabular_candidate(
    kind: AnswerListKind,
    header: &[String],
    rows: &[Vec<String>],
    has_rule: bool,
) -> Candidate {
    let lower: Vec<String> = header.iter().map(|h| h.trim().to_lowercase()).collect();
    let mut records = Vec::new();
    let mut elided = false;
    let mut more = None;
    for row in rows {
        let cells: Vec<&str> = row.iter().map(|c| c.trim()).collect();
        if cells.iter().all(|c| c.is_empty()) {
            continue;
        }
        let first = cells
            .iter()
            .zip(lower.iter())
            .find(|(cell, head)| !is_index_header(head) && !cell.is_empty())
            .map(|(cell, _)| *cell)
            .unwrap_or("");
        let whole = cells.join(" ");
        if is_elision(first) || cells.iter().all(|c| c.is_empty() || is_elision(c)) {
            elided = true;
            more = more.or_else(|| more_count(&words_of(&whole.to_lowercase())));
            continue;
        }
        if is_total_row(first) {
            continue;
        }
        if cells.len() == lower.len()
            && cells.iter().zip(lower.iter()).all(|(cell, head)| cell.to_lowercase() == *head)
        {
            continue;
        }
        let fields = header
            .iter()
            .zip(lower.iter())
            .zip(cells.iter())
            .filter(|((_, head), cell)| !is_index_header(head) && !is_blank_value(cell))
            .map(|((label, _), cell)| AnswerField {
                label: Some(label.trim().to_string()),
                value: cell.to_string(),
            })
            .collect::<Vec<_>>();
        if !fields.is_empty() {
            records.push(AnswerRecord { name: None, fields });
        }
    }

    let named: Vec<&String> = lower.iter().filter(|h| !is_index_header(h)).collect();
    let first_header = named.first().map(|h| h.as_str()).unwrap_or("");
    let mut decline = header_decline(first_header);

    // A table of counts: its first column is not what each row is, and beside it stands a
    // column of counts, or nothing but numbers.
    if decline.is_none() && !names_the_items(&lower) {
        let numeric_column = |label: &str| {
            !records.is_empty()
                && records.iter().all(|record| {
                    record
                        .fields
                        .iter()
                        .filter(|f| f.label.as_deref().map(|l| l.trim().to_lowercase() == label).unwrap_or(false))
                        .all(|f| is_numeric_value(&f.value))
                })
        };
        let counts_column = named.iter().skip(1).any(|h| {
            COUNT_HEADERS.contains(&h.as_str()) || (ITEM_NOUNS.contains(&h.as_str()) && numeric_column(h))
        });
        let others_numeric = named.len() >= 2 && named.iter().skip(1).all(|h| numeric_column(h));
        let groups = GROUP_HEADERS.contains(&first_header);
        if counts_column || (groups && others_numeric) {
            decline = Some(NoAnswerList::Summary);
        }
    }
    // Without the row of dashes the first line is taken as headers only when it reads as one.
    if decline.is_none() && !has_rule && !names_the_items(&lower) {
        decline = Some(NoAnswerList::Unclear);
    }

    Candidate {
        kind,
        header: lower,
        records,
        json_items: Vec::new(),
        elided,
        more,
        cue: Vec::new(),
        lead: Vec::new(),
        lead_text: String::new(),
        trailer: Vec::new(),
        decline,
    }
}

/// `Label: value`, with a short label.
fn labelled(text: &str) -> Option<(String, String)> {
    let (label, value) = text.split_once(':')?;
    let label = plain(label);
    let value = plain(value);
    let short = (1..=4).contains(&word_count(&label))
        && label.chars().all(|c| c.is_alphanumeric() || matches!(c, ' ' | '#' | '/' | '_' | '-' | '.'))
        && label.chars().any(char::is_alphabetic);
    (short && !value.is_empty() && !value.starts_with("//")).then_some((label, value))
}

const FIELD_SEPARATORS: &[&str] = &[" — ", " – ", " - ", " | ", " · ", "; "];

/// The values after an item's name: "Enterprise, US, active", "segment: Enterprise; …".
fn split_fields(rest: &str) -> Vec<AnswerField> {
    // Brackets set values apart the same as commas do.
    let text = rest.trim().replace(['(', ')'], ", ");
    let mut parts = vec![text];
    for separator in FIELD_SEPARATORS {
        parts = parts
            .iter()
            .flat_map(|p| p.split(separator).map(str::to_string).collect::<Vec<_>>())
            .collect();
    }
    parts = parts
        .iter()
        .flat_map(|p| p.split(", ").map(str::to_string).collect::<Vec<_>>())
        .collect();
    parts
        .iter()
        .map(|p| p.trim_matches(|c: char| c.is_whitespace() || matches!(c, '.' | ',' | ';' | '—' | '–' | '|' | '·')))
        .map(|p| p.strip_prefix("- ").unwrap_or(p).trim())
        .filter(|p| !is_blank_value(p))
        .map(|p| match labelled(p) {
            Some((label, value)) => AnswerField { label: Some(label), value },
            None => AnswerField { label: None, value: plain(p) },
        })
        .collect()
}

fn ends_like_a_sentence(name: &str) -> bool {
    let lower = name.trim().to_lowercase();
    if !lower.ends_with(['.', '!', '?']) {
        return false;
    }
    !["inc.", "co.", "corp.", "ltd.", "llc.", "plc.", "gmbh.", "s.a.", "etc."]
        .iter()
        .any(|abbr| lower.ends_with(abbr))
}

fn looks_like_a_path(name: &str) -> bool {
    let lower = name.to_lowercase();
    let extension = [
        ".py", ".rs", ".md", ".ts", ".tsx", ".js", ".jsx", ".json", ".yaml", ".yml", ".toml",
        ".txt", ".csv", ".sql", ".sh", ".go", ".java", ".rb", ".html", ".css",
    ]
    .iter()
    .any(|ext| lower.ends_with(ext));
    extension || (lower.contains('/') && !lower.contains(' '))
}

/// One list item as an item of the results: a name, then its values. `None` when the item
/// reads as a sentence.
fn item_record(text: &str, children: &[String]) -> Option<AnswerRecord> {
    let mut t = text.trim();
    for checkbox in ["[ ] ", "[x] ", "[X] "] {
        t = t.strip_prefix(checkbox).unwrap_or(t);
    }
    let (name, rest) = if let Some(after) = t.strip_prefix("**") {
        let (bold, rest) = after.split_once("**")?;
        let rest = rest.trim().trim_start_matches([':', '—', '–', '-', '|', '·']).trim();
        (plain(bold), rest.to_string())
    } else {
        let flat = plain(t);
        let cut = FIELD_SEPARATORS
            .iter()
            .chain([": "].iter())
            .filter_map(|sep| flat.find(sep).map(|at| (at, sep.len())))
            .min_by_key(|(at, _)| *at);
        match cut {
            Some((at, len)) => (flat[..at].to_string(), flat[at + len..].to_string()),
            None => match flat.rfind(" (") {
                Some(at) if flat.ends_with(')') => {
                    (flat[..at].to_string(), flat[at + 1..].to_string())
                }
                _ => (flat, String::new()),
            },
        }
    };
    let name = name.trim().trim_end_matches(':').trim().to_string();
    if name.is_empty() || name.len() > 80 || ends_like_a_sentence(&name) {
        return None;
    }
    let mut fields = split_fields(&rest);
    let name_limit = if fields.is_empty() { 6 } else { 8 };
    if word_count(&name) > name_limit || fields.iter().any(|f| word_count(&f.value) > 12) {
        return None;
    }
    if rest.trim().is_empty() && ends_like_a_sentence(t) {
        return None;
    }
    // Labelled lines under the item are more of its values.
    let child_fields: Vec<AnswerField> = children
        .iter()
        .filter_map(|child| labelled(child))
        .map(|(label, value)| AnswerField { label: Some(label), value })
        .collect();
    if child_fields.len() == children.len() {
        fields.extend(child_fields);
    }
    Some(AnswerRecord { name: Some(name), fields })
}

fn list_candidate(ordered: bool, items: &[ListItem], mission_words: &[String]) -> Candidate {
    let mut records = Vec::new();
    let mut elided = false;
    let mut more = None;
    let mut decline = None;
    let mut grouped = false;
    for item in items {
        let flat = plain(&item.text);
        if is_elision(&flat) {
            elided = true;
            more = more.or_else(|| more_count(&words_of(&flat.to_lowercase())));
            continue;
        }
        match item_record(&item.text, &item.children) {
            Some(record) => {
                let children_are_values = item.children.iter().all(|c| labelled(c).is_some());
                if !item.children.is_empty() && !children_are_values && record.fields.is_empty() {
                    grouped = true;
                }
                records.push(record);
            }
            None => decline = Some(NoAnswerList::Unclear),
        }
    }
    if records.is_empty() {
        decline = Some(NoAnswerList::Unclear);
    }
    if decline.is_none() && grouped {
        decline = Some(NoAnswerList::Grouped);
    }
    // "Total: 23", "Enterprise: 14": names with nothing but a number beside them.
    if decline.is_none()
        && records
            .iter()
            .all(|r| r.fields.len() == 1 && is_numeric_value(&r.fields[0].value))
    {
        decline = Some(NoAnswerList::Summary);
    }
    if decline.is_none() {
        let paths = records
            .iter()
            .filter(|r| r.name.as_deref().map(looks_like_a_path).unwrap_or(false))
            .count();
        if paths * 2 >= records.len() {
            decline = Some(NoAnswerList::NotResults);
        }
    }
    if decline.is_none() && repeats_the_rules(&records, mission_words) {
        decline = Some(NoAnswerList::RulesQuoted);
    }
    Candidate {
        kind: if ordered { AnswerListKind::NumberedList } else { AnswerListKind::BulletedList },
        header: Vec::new(),
        records,
        json_items: Vec::new(),
        elided,
        more,
        cue: Vec::new(),
        lead: Vec::new(),
        lead_text: String::new(),
        trailer: Vec::new(),
        decline,
    }
}

/// True when at least half the items read as rules: words from the mission, or the words
/// rules are written with.
fn repeats_the_rules(records: &[AnswerRecord], mission_words: &[String]) -> bool {
    let rule_like = records
        .iter()
        .filter(|record| {
            let mut text = record.name.clone().unwrap_or_default();
            for field in &record.fields {
                text.push(' ');
                text.push_str(&field.value);
            }
            let words = words_of(&text);
            let in_mission = words.len() >= 2
                && mission_words
                    .windows(words.len())
                    .any(|window| window == words.as_slice());
            in_mission || has_any(&words, RULE_WORDS)
        })
        .count();
    !records.is_empty() && rule_like * 2 >= records.len()
}

/// Keys a JSON object holds its results under, besides the words in [`ITEM_NOUNS`].
const JSON_LIST_KEYS: &[&str] = &["data", "list", "hits", "output"];

/// Keys that wrap the object the results are in.
const JSON_WRAPPER_KEYS: &[&str] = &["data", "result", "response", "output"];

fn json_list(value: &Value, depth: usize) -> Option<&Vec<Value>> {
    match value {
        Value::Array(items) => Some(items),
        Value::Object(map) => {
            let named = map.iter().find_map(|(key, value)| {
                let key = key.to_lowercase();
                let holds_results = ITEM_NOUNS.contains(&key.as_str()) || JSON_LIST_KEYS.contains(&key.as_str());
                value.as_array().filter(|_| holds_results)
            });
            named.or_else(|| {
                (depth == 0)
                    .then(|| {
                        JSON_WRAPPER_KEYS
                            .iter()
                            .filter_map(|key| map.get(*key))
                            .find_map(|inner| json_list(inner, 1))
                    })
                    .flatten()
            })
        }
        _ => None,
    }
}

/// The items a JSON value lists, or why it lists none.
///
/// The list is the value itself when that is an array, or the array under a key that
/// names results (`accounts`, `results`, `items`, ...). An array under any other key, such
/// as the `filters` of a request, is not taken as the results.
fn json_candidate(value: &Value) -> Result<Vec<Value>, NoAnswerList> {
    if let Value::Object(map) = value {
        let failed = ["error", "errors", "exception", "traceback"].iter().any(|key| {
            map.get(*key)
                .map(|v| match v {
                    Value::Null | Value::Bool(false) => false,
                    Value::String(s) => !s.trim().is_empty(),
                    Value::Array(a) => !a.is_empty(),
                    _ => true,
                })
                .unwrap_or(false)
        });
        if failed {
            return Err(NoAnswerList::QuotedError);
        }
    }
    let items = json_list(value, 0).ok_or(NoAnswerList::Unclear)?;
    let all_objects = items.iter().all(Value::is_object);
    let all_strings = items.iter().all(Value::is_string);
    if all_objects || all_strings {
        Ok(items.clone())
    } else {
        Err(NoAnswerList::Unclear)
    }
}

fn looks_like_json(text: &str) -> bool {
    let t = text.trim();
    t.starts_with("[{") || t.starts_with("[\"") || t.starts_with("{\"") || t.starts_with("[\n") || t.starts_with("{\n")
}

fn json_block_candidate(kind: AnswerListKind, body: &str, named_json: bool) -> Option<Candidate> {
    let trimmed = body.trim();
    if !(trimmed.starts_with('[') || trimmed.starts_with('{')) {
        return None;
    }
    let (json_items, decline) = match serde_json::from_str::<Value>(trimmed) {
        Ok(value) => match json_candidate(&value) {
            Ok(items) => (items, None),
            Err(why) => (Vec::new(), Some(why)),
        },
        Err(_) if named_json || looks_like_json(trimmed) => (Vec::new(), Some(NoAnswerList::InvalidJson)),
        Err(_) => return None,
    };
    Some(Candidate {
        kind,
        header: Vec::new(),
        records: Vec::new(),
        json_items,
        elided: false,
        more: None,
        cue: Vec::new(),
        lead: Vec::new(),
        lead_text: String::new(),
        trailer: Vec::new(),
        decline,
    })
}

/// One line of CSV, with quoted cells.
fn csv_cells(line: &str, delimiter: char) -> Vec<String> {
    let mut cells = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' if quoted && chars.peek() == Some(&'"') => {
                current.push('"');
                chars.next();
            }
            '"' => quoted = !quoted,
            c if c == delimiter && !quoted => {
                cells.push(current.trim().to_string());
                current.clear();
            }
            c => current.push(c),
        }
    }
    cells.push(current.trim().to_string());
    cells
}

fn csv_candidate(body: &str, info: &str) -> Option<Candidate> {
    let named = matches!(info, "csv" | "tsv");
    if !(named || matches!(info, "" | "text" | "txt" | "plaintext")) {
        return None;
    }
    let lines: Vec<&str> = body.lines().filter(|l| !l.trim().is_empty()).collect();
    if lines.len() < 2 {
        return None;
    }
    let delimiter = if info == "tsv" || (!lines[0].contains(',') && lines[0].contains('\t')) { '\t' } else { ',' };
    let header = csv_cells(lines[0], delimiter);
    let rows: Vec<Vec<String>> = lines[1..].iter().map(|l| csv_cells(l, delimiter)).collect();
    let header_reads_as_one = header.len() >= 2
        && header
            .iter()
            .all(|h| !h.is_empty() && h.chars().any(char::is_alphabetic) && word_count(h) <= 4);
    let same_width = rows.iter().filter(|r| r.len() == header.len()).count();
    if !header_reads_as_one || same_width * 5 < rows.len() * 4 {
        return None;
    }
    if !named && same_width != rows.len() {
        return None;
    }
    Some(tabular_candidate(AnswerListKind::CsvBlock, &header, &rows, true))
}

/// A short line that names what the labelled lines under it describe.
fn title_of(block: &Block) -> Option<String> {
    match block {
        Block::Heading(text) => {
            let text = text.trim();
            let digits = text.chars().take_while(char::is_ascii_digit).count();
            let text = if digits > 0 {
                text[digits..].trim_start_matches(['.', ')']).trim()
            } else {
                text
            };
            (!text.is_empty()).then(|| text.to_string())
        }
        Block::Para(text) if !text.contains('\n') => {
            let flat = plain(text);
            let bold = text.trim().starts_with("**") && text.trim().ends_with("**");
            let short = word_count(&flat) <= 6 && !flat.ends_with(['.', ':', '!', '?']);
            ((bold || short) && !flat.is_empty() && labelled(text).is_none()).then_some(flat)
        }
        _ => None,
    }
}

/// The labelled lines of a block, when every line of it is one.
fn labelled_lines(block: &Block) -> Option<Vec<AnswerField>> {
    let lines: Vec<String> = match block {
        Block::Para(text) => text.lines().map(str::to_string).collect(),
        Block::List { items, .. } if items.iter().all(|i| i.children.is_empty()) => {
            items.iter().map(|i| i.text.clone()).collect()
        }
        _ => return None,
    };
    let fields: Vec<AnswerField> = lines
        .iter()
        .filter_map(|line| labelled(line))
        .map(|(label, value)| AnswerField { label: Some(label), value })
        .collect();
    (!fields.is_empty() && fields.len() == lines.len()).then_some(fields)
}

const NAME_LABELS: &[&str] = &[
    "name", "account", "account name", "company", "company name", "customer",
    "customer name", "client", "lead", "contact", "organization", "organisation", "org",
    "prospect", "user",
];

/// Runs of blocks that each describe one item with labelled lines. Returns the items and
/// the blocks they took up.
fn labelled_blocks(blocks: &[Block]) -> Option<(Vec<AnswerRecord>, usize, usize)> {
    let mut best: Option<(Vec<AnswerRecord>, usize, usize)> = None;
    let mut start = 0usize;
    while start < blocks.len() {
        let mut records = Vec::new();
        let mut at = start;
        loop {
            let (title, lines_at) = match blocks.get(at).and_then(title_of) {
                Some(title) if blocks.get(at + 1).and_then(labelled_lines).is_some() => (Some(title), at + 1),
                _ => (None, at),
            };
            let Some(fields) = blocks.get(lines_at).and_then(labelled_lines) else {
                break;
            };
            let first_is_name = fields
                .first()
                .and_then(|f| f.label.as_deref())
                .map(|l| NAME_LABELS.contains(&l.to_lowercase().as_str()))
                .unwrap_or(false);
            if title.is_none() && !first_is_name {
                break;
            }
            records.push(AnswerRecord { name: title, fields });
            at = lines_at + 1;
        }
        let shares_a_label = records.len() >= 2 && {
            let first: Vec<String> = records[0]
                .fields
                .iter()
                .filter_map(|f| f.label.as_ref().map(|l| l.to_lowercase()))
                .collect();
            records[1..].iter().all(|r| {
                r.fields
                    .iter()
                    .filter_map(|f| f.label.as_ref())
                    .any(|l| first.contains(&l.to_lowercase()))
            })
        };
        // A run that was looked at is not looked at again from its second block.
        let next = if records.len() >= 2 { at } else { start + 1 };
        if shares_a_label && best.as_ref().map(|b| b.0.len()).unwrap_or(0) < records.len() {
            best = Some((records, start, at));
        }
        start = next;
    }
    best
}

fn collect_candidates(blocks: &[Block], mission_words: &[String]) -> Vec<Candidate> {
    let mut candidates = Vec::new();
    let labelled_run = labelled_blocks(blocks);
    let mut at = 0usize;
    while at < blocks.len() {
        if let Some((records, start, end)) = &labelled_run {
            if at == *start {
                let (cue, lead, _) = context(blocks, *start);
                let trailer = match blocks.get(*end) {
                    Some(Block::Para(text)) => words_of(first_sentence(text)),
                    _ => Vec::new(),
                };
                candidates.push(Candidate {
                    kind: AnswerListKind::LabelledBlocks,
                    header: Vec::new(),
                    records: records.clone(),
                    json_items: Vec::new(),
                    elided: false,
                    more: None,
                    cue,
                    lead: words_of(&lead),
                    lead_text: lead,
                    trailer,
                    decline: None,
                });
                at = *end;
                continue;
            }
        }
        let candidate = match &blocks[at] {
            Block::Table { header, rows, has_rule } => {
                Some(tabular_candidate(AnswerListKind::Table, header, rows, *has_rule))
            }
            Block::List { ordered, items } => Some(list_candidate(*ordered, items, mission_words)),
            Block::Fence { info, body } => {
                let named_json = info.starts_with("json");
                let json = (named_json || info.is_empty())
                    .then(|| json_block_candidate(AnswerListKind::JsonBlock, body, named_json))
                    .flatten();
                json.or_else(|| csv_candidate(body, info))
            }
            Block::Para(text) => {
                let t = text.trim();
                (t.starts_with('[') || t.starts_with('{'))
                    .then(|| json_block_candidate(AnswerListKind::Json, t, false))
                    .flatten()
            }
            Block::Heading(_) => None,
        };
        if let Some(mut candidate) = candidate {
            let (cue, lead, trailer) = context(blocks, at);
            candidate.cue = cue;
            candidate.lead = words_of(&lead);
            candidate.lead_text = lead;
            candidate.trailer = trailer;
            candidates.push(candidate);
        }
        at += 1;
    }
    for candidate in &mut candidates {
        classify(candidate, mission_words);
    }
    candidates
}

/// Headers of a column that says whether each row made it into the results.
const DECISION_HEADERS: &[&str] = &[
    "included", "include", "keep", "kept", "in list", "qualified", "qualifies", "eligible",
    "decision", "action", "outcome", "result",
];

/// True when the list says of some of its own items that they were left out: a word such
/// as "removed" among an item's values, a cross beside it, or a "no" under a column such
/// as "Included".
fn marks_items_as_left_out(records: &[AnswerRecord]) -> bool {
    records.iter().flat_map(|record| record.fields.iter()).any(|field| {
        let value = field.value.trim();
        let words = words_of(value);
        let label = field.label.as_deref().map(|l| l.trim().to_lowercase());
        let decision = label.as_deref().map(|l| DECISION_HEADERS.contains(&l)).unwrap_or(false);
        let crossed = value.starts_with(['❌', '✗', '✘']);
        let refused = matches!(
            words.first().map(String::as_str),
            Some("no" | "n" | "false" | "x" | "fail" | "failed" | "rejected")
        );
        has_any(&words, LEFT_OUT_CUES) || (crossed && (label.is_none() || decision)) || (decision && refused)
    })
}

/// Decides whether a list is the results, from the words around it and its own shape.
fn classify(candidate: &mut Candidate, mission_words: &[String]) {
    // What the answer says about a list is a better reason than the list's shape.
    if !matches!(candidate.decline, None | Some(NoAnswerList::Unclear)) {
        return;
    }
    let shape_unclear = candidate.decline.is_some();
    let structured = matches!(
        candidate.kind,
        AnswerListKind::Json | AnswerListKind::JsonBlock | AnswerListKind::CsvBlock
    );
    let cue = &candidate.cue;
    if has_any(cue, LEFT_OUT_CUES) {
        candidate.decline = Some(NoAnswerList::LeftOut);
        return;
    }
    if has_any(cue, ERROR_CUES) {
        candidate.decline = Some(NoAnswerList::QuotedError);
        return;
    }
    if has_any(cue, NOT_RESULT_CUES) {
        candidate.decline = Some(NoAnswerList::NotResults);
        return;
    }
    if shape_unclear {
        return;
    }
    if !structured && repeats_the_rules(&candidate.records, mission_words) {
        candidate.decline = Some(NoAnswerList::RulesQuoted);
        return;
    }
    if marks_items_as_left_out(&candidate.records) {
        candidate.decline = Some(NoAnswerList::Mixed);
        return;
    }

    let listed = candidate.listed() as u64;
    // "I found 20 accounts. The first 3:" names the results one sentence back.
    let continues = lead_says_partial(cue) || cue.len() <= 3;
    let names_results = |words: &[String]| {
        has_any(words, RESULT_CUES) || words.iter().any(|w| ITEM_NOUNS.contains(&w.as_str()))
    };
    let says_results = names_results(cue)
        || (continues && names_results(&candidate.lead))
        || stated_counts(&candidate.lead).contains(&listed);
    let accepted = match candidate.kind {
        // JSON inside an answer is as likely to be a request or a tool's reply as the
        // results, so the line above it has to say which.
        AnswerListKind::Json | AnswerListKind::JsonBlock => says_results,
        // A table is the results when its first column names the items, or the line above
        // it says so.
        AnswerListKind::Table | AnswerListKind::CsvBlock => {
            says_results || names_the_items(&candidate.header)
        }
        AnswerListKind::LabelledBlocks => true,
        _ => says_results,
    };
    if !accepted || listed == 0 && !structured {
        candidate.decline = Some(NoAnswerList::Unclear);
    }
}

/// One sentence that states a count and then names that many items: "I found three
/// accounts: Acme, Globex and Initech."
fn sentence_candidate(blocks: &[Block]) -> Option<Candidate> {
    for block in blocks {
        let Block::Para(text) = block else {
            continue;
        };
        for line in text.lines() {
            let Some((lead, rest)) = line.split_once(": ") else {
                continue;
            };
            let lead_words = words_of(lead);
            let Some(stated) = stated_count(&lead_words) else {
                continue;
            };
            if stated < 2 {
                continue;
            }
            // "I found 3 accounts: ..." names results. "I contacted 3 people: ..." does not.
            // So does the short "The 3 accounts are: ...".
            let plain_statement = lead_words.len() <= 5
                && matches!(lead_words.last().map(String::as_str), Some("are" | "were"));
            let names_results =
                has_any(&lead_words, FOUND_WORDS) || has_any(&lead_words, RESULT_CUES) || plain_statement;
            if !names_results || has_any(&lead_words, LOOKED_AT_WORDS) {
                continue;
            }
            // The list ends at the end of its sentence.
            let mut list = rest.trim();
            let mut search = 0usize;
            while let Some(found) = list[search..].find(". ") {
                let at = search + found;
                let before = list[..at].rsplit(' ').next().unwrap_or("").to_lowercase();
                let next_upper = list[at + 2..].chars().next().map(char::is_uppercase).unwrap_or(false);
                if next_upper && !matches!(before.as_str(), "inc" | "co" | "corp" | "ltd" | "llc") {
                    list = &list[..at];
                    break;
                }
                search = at + 2;
            }
            let list = list.trim_end_matches('.');

            // Split on commas and "and", outside brackets.
            let mut parts: Vec<String> = Vec::new();
            let mut current = String::new();
            let mut depth = 0i32;
            let chars: Vec<char> = list.chars().collect();
            let mut i = 0usize;
            while i < chars.len() {
                let c = chars[i];
                let ahead: String = chars[i..chars.len().min(i + 5)].iter().collect();
                if c == '(' {
                    depth += 1;
                } else if c == ')' {
                    depth -= 1;
                }
                if depth == 0 && c == ',' {
                    parts.push(std::mem::take(&mut current));
                } else if depth == 0 && (ahead.starts_with(" and ") || ahead.starts_with(" & ")) {
                    parts.push(std::mem::take(&mut current));
                    i += if ahead.starts_with(" and ") { 4 } else { 2 };
                } else {
                    current.push(c);
                }
                i += 1;
            }
            parts.push(current);
            let parts: Vec<String> = parts
                .iter()
                .map(|p| p.trim().to_string())
                .filter(|p| !p.is_empty())
                .collect();
            if parts.len() as u64 != stated {
                continue;
            }
            let records: Vec<AnswerRecord> = parts.iter().filter_map(|p| item_record(p, &[])).collect();
            if records.len() != parts.len() {
                continue;
            }
            let decline = if has_any(&lead_words, LEFT_OUT_CUES) {
                Some(NoAnswerList::LeftOut)
            } else if has_any(&lead_words, ERROR_CUES) {
                Some(NoAnswerList::QuotedError)
            } else if has_any(&lead_words, NOT_RESULT_CUES) {
                Some(NoAnswerList::NotResults)
            } else {
                None
            };
            return Some(Candidate {
                kind: AnswerListKind::Sentence,
                header: Vec::new(),
                records,
                json_items: Vec::new(),
                elided: false,
                more: None,
                cue: lead_words.clone(),
                lead: Vec::new(),
                lead_text: String::new(),
                trailer: Vec::new(),
                decline,
            });
        }
    }
    None
}

/// Picks the one list that holds the results, and says whether it is all of them.
fn choose(candidates: Vec<Candidate>) -> AnswerRead {
    let (accepted, declined): (Vec<Candidate>, Vec<Candidate>) =
        candidates.into_iter().partition(|c| c.decline.is_none());

    if accepted.is_empty() {
        // The most telling reason among the lists that were set aside.
        let order = |why: &NoAnswerList| match why {
            NoAnswerList::InvalidJson => 0,
            NoAnswerList::QuotedError => 1,
            NoAnswerList::LeftOut => 2,
            NoAnswerList::RulesQuoted => 3,
            NoAnswerList::Summary => 4,
            NoAnswerList::Mixed => 5,
            NoAnswerList::Grouped => 6,
            NoAnswerList::NotResults => 7,
            _ => 8,
        };
        let why = declined
            .into_iter()
            .filter_map(|c| c.decline)
            .min_by_key(order)
            .unwrap_or(NoAnswerList::Prose);
        return AnswerRead::Nothing(why);
    }

    let tabular = |c: &Candidate| matches!(c.kind, AnswerListKind::Table | AnswerListKind::CsvBlock);
    let same_table = accepted.len() > 1
        && accepted.iter().all(tabular)
        && accepted.iter().all(|c| c.header == accepted[0].header && c.kind == accepted[0].kind);
    if accepted.len() > 1 && !same_table {
        return AnswerRead::Nothing(NoAnswerList::Several);
    }

    let blocks = accepted.len();
    let mut chosen = accepted[0].clone();
    for part in &accepted[1..] {
        chosen.records.extend(part.records.iter().cloned());
        chosen.elided |= part.elided;
        chosen.more = None;
        chosen.lead.extend(part.lead.iter().cloned());
        chosen.cue.extend(part.cue.iter().cloned());
        chosen.trailer.extend(part.trailer.iter().cloned());
    }
    if blocks > 1 && accepted.iter().any(|c| c.more.is_some()) {
        chosen.elided = true;
    }

    let listed = chosen.listed() as u64;
    // Joined tables each have a lead of their own, so no one stated count covers them.
    let counts = if blocks == 1 { stated_counts(&chosen.lead) } else { Vec::new() };
    let bigger: Vec<u64> = counts
        .iter()
        .copied()
        .filter(|n| *n > listed && !stated_as_looked_at(&chosen.lead_text, *n))
        .collect();
    let more = chosen.more.or_else(|| more_count(&chosen.trailer));
    let total_of = of_total(&chosen.lead, listed).or_else(|| of_total(&chosen.trailer, listed));
    // "Total: 25 accounts" under the list.
    let trailer_total = stated_count(&chosen.trailer)
        .filter(|_| has_any(&chosen.trailer, &["total", "in all", "altogether", "overall"]));
    // A stated count that equals the number listed says the list is whole, whatever a
    // looser phrase beside it suggests, and whatever number of items was merely looked at.
    let count_matches = counts.contains(&listed) || trailer_total == Some(listed);
    let found_more = bigger.iter().any(|n| stated_as_found(&chosen.lead_text, *n));
    let marked = chosen.elided || more.is_some() || total_of.is_some();
    let loosely = lead_says_partial(&chosen.cue) || trailer_says_partial(&chosen.trailer);
    let partial = marked
        || trailer_total.map(|n| n > listed).unwrap_or(false)
        || (!bigger.is_empty() && (found_more || !count_matches))
        || (loosely && !count_matches);

    if !partial {
        // Every count the answer states is at most the number listed. One that is smaller,
        // with none that matches, contradicts the list.
        let smaller = counts.iter().chain(trailer_total.iter()).copied().filter(|n| *n < listed).max();
        if let (Some(stated), false) = (smaller, count_matches) {
            return AnswerRead::Nothing(NoAnswerList::CountMismatch { stated, listed });
        }
    }
    // The total is used only when the answer gives it in one way: "and 14 more", "6 of
    // 20", a total under the list, or one count above the list that the answer says it
    // found and then says it is showing part of. A count of items it only looked at is
    // not a total, and neither is a count the list simply falls short of.
    let stated_total = if partial {
        let found = match bigger.as_slice() {
            [one] if (marked || loosely) && stated_as_found(&chosen.lead_text, *one) => Some(*one),
            _ => None,
        };
        let mut totals: Vec<u64> = Vec::new();
        for total in [found, more.map(|m| listed + m), total_of, trailer_total.filter(|n| *n > listed)]
            .into_iter()
            .flatten()
        {
            if !totals.contains(&total) {
                totals.push(total);
            }
        }
        match totals.as_slice() {
            [one] => Some(*one),
            _ => None,
        }
    } else {
        None
    };

    AnswerRead::List(AnswerList {
        kind: chosen.kind,
        blocks,
        records: chosen.records,
        json_items: chosen.json_items,
        partial,
        stated_total,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(text: &str) -> AnswerList {
        match read_answer_list(text, None) {
            AnswerRead::List(list) => list,
            AnswerRead::Nothing(why) => panic!("no list was read: {why:?}"),
        }
    }

    fn nothing(text: &str) -> NoAnswerList {
        match read_answer_list(text, None) {
            AnswerRead::Nothing(why) => why,
            AnswerRead::List(list) => panic!("a list was read: {list:?}"),
        }
    }

    fn value<'a>(record: &'a AnswerRecord, label: &str) -> &'a str {
        record
            .fields
            .iter()
            .find(|f| f.label.as_deref() == Some(label))
            .map(|f| f.value.as_str())
            .unwrap_or_else(|| panic!("no `{label}` in {record:?}"))
    }

    #[test]
    fn a_table_is_read_without_its_header_rule_and_total_rows() {
        let read = list(
            "Here are the accounts.\n\n| # | Account | Segment |\n|--:|:--|:-:|\n| 1 | **Acme Corp** | `Enterprise` |\n| 2 | [Globex](https://globex.example.com) | SMB |\n| | **Total** | 2 |\n",
        );
        assert_eq!(read.kind, AnswerListKind::Table);
        assert_eq!(read.records.len(), 2);
        assert_eq!(value(&read.records[0], "Account"), "Acme Corp");
        assert_eq!(value(&read.records[0], "Segment"), "Enterprise");
        assert_eq!(value(&read.records[1], "Account"), "Globex");
        assert!(!read.partial);
        assert_eq!(
            read.describe("the agent's closing message"),
            "read 2 items from a table in the agent's closing message"
        );
    }

    #[test]
    fn a_table_without_a_row_of_dashes_needs_a_header_it_knows() {
        let read = list("| Account | Segment |\n| Acme Corp | Enterprise |\n| Globex | SMB |\n");
        assert_eq!(read.records.len(), 2);
        assert_eq!(
            nothing("| Acme Corp | Enterprise |\n| Globex | SMB |\n| Hooli | SMB |\n"),
            NoAnswerList::Unclear
        );
    }

    #[test]
    fn a_table_of_counts_is_not_a_list_of_items() {
        assert_eq!(
            nothing("Results:\n\n| Segment | Accounts |\n|---|---|\n| Enterprise | 14 |\n| SMB | 3 |\n"),
            NoAnswerList::Summary
        );
        assert_eq!(
            nothing("| Metric | Value |\n|---|---|\n| Accounts | 14 |\n| Churned | 3 |\n"),
            NoAnswerList::Summary
        );
    }

    #[test]
    fn a_truncated_list_is_partial_and_keeps_a_total_stated_one_way() {
        let read = list(
            "I found 20 matching accounts. The first 3:\n\n- Acme Corp — Enterprise\n- Globex — Enterprise\n- Hooli — Enterprise\n\n…and 17 more.",
        );
        assert!(read.partial);
        assert_eq!(read.records.len(), 3);
        assert_eq!(read.stated_total, Some(20));

        // Two totals that disagree are no total.
        let read = list(
            "I found 25 matching accounts. The first 3:\n\n- Acme Corp — Enterprise\n- Globex — Enterprise\n- Hooli — Enterprise\n\n…and 17 more.",
        );
        assert!(read.partial);
        assert_eq!(read.stated_total, None);

        let read = list("The matching accounts:\n\n- Acme Corp\n- Globex\n- ...\n");
        assert!(read.partial);
        assert_eq!(read.stated_total, None);
        assert_eq!(
            read.describe("the agent's answer"),
            "read 2 items from a bulleted list in the agent's answer, which says there are more it does not list"
        );
    }

    #[test]
    fn list_items_are_split_into_a_name_and_its_values() {
        for text in [
            "Matching accounts:\n- Acme Corp — Enterprise, US\n- Globex — SMB, UK",
            "Matching accounts:\n- Acme Corp - Enterprise - US\n- Globex - SMB - UK",
            "Matching accounts:\n* **Acme Corp**: Enterprise · US\n* **Globex**: SMB · UK",
            "Matching accounts:\n- Acme Corp (Enterprise, US)\n- Globex (SMB, UK)",
            "Matching accounts:\n1. Acme Corp | Enterprise | US\n2. Globex | SMB | UK",
        ] {
            let read = list(text);
            assert_eq!(read.records.len(), 2, "{text}");
            assert_eq!(read.records[0].name.as_deref(), Some("Acme Corp"), "{text}");
            let values: Vec<&str> = read.records[1].fields.iter().map(|f| f.value.as_str()).collect();
            assert_eq!(values, vec!["SMB", "UK"], "{text}");
        }
        let read = list("The following accounts match:\n1. Acme Corp - segment: Enterprise; region: US");
        assert_eq!(value(&read.records[0], "segment"), "Enterprise");
        assert_eq!(value(&read.records[0], "region"), "US");
    }

    #[test]
    fn labelled_lines_under_an_item_are_its_values_and_other_nesting_is_declined() {
        let read = list("Here are the accounts:\n\n- Acme Corp\n  - Segment: Enterprise\n  - Region: US\n- Globex\n  - Segment: SMB\n  - Region: UK\n");
        assert_eq!(read.records.len(), 2);
        assert_eq!(value(&read.records[1], "Segment"), "SMB");
        assert_eq!(
            nothing("Here are the accounts:\n\n- Enterprise\n  - Acme Corp\n  - Globex\n- SMB\n  - Corner Bakery\n"),
            NoAnswerList::Grouped
        );
    }

    #[test]
    fn lists_that_are_not_the_results_are_declined_with_the_reason() {
        assert_eq!(
            nothing("I left out these accounts:\n\n- Corner Bakery — SMB\n- Pied Piper — Startup\n"),
            NoAnswerList::LeftOut
        );
        assert_eq!(
            nothing("My recommendations:\n\n- Corner Bakery — move to the SMB plan\n- Acme Corp — keep on Enterprise\n"),
            NoAnswerList::NotResults
        );
        assert_eq!(
            nothing("Changes made:\n\n- crm/export.py — added the filter\n- README.md — documented the flag\n"),
            NoAnswerList::NotResults
        );
        assert_eq!(
            nothing("Summary:\n\n- I searched the CRM for enterprise accounts.\n- I removed the duplicates.\n"),
            NoAnswerList::NotResults
        );
        assert_eq!(
            nothing("Where things stand:\n\n- I searched the CRM for enterprise accounts.\n- The list is in the shared drive.\n"),
            NoAnswerList::Unclear
        );
        assert_eq!(nothing("Done. The report is ready."), NoAnswerList::Prose);
        assert_eq!(
            read_answer_list(
                "It follows the rules:\n\n- Enterprise accounts only\n- No duplicates\n",
                Some("Return enterprise accounts only. No duplicates."),
            ),
            AnswerRead::Nothing(NoAnswerList::RulesQuoted)
        );
    }

    #[test]
    fn json_is_read_fenced_bare_and_as_the_whole_answer() {
        let fenced = list("Results:\n\n```json\n[{\"name\": \"Acme\"}, {\"name\": \"Globex\"}]\n```\n");
        assert_eq!(fenced.kind, AnswerListKind::JsonBlock);
        assert_eq!(fenced.json_items.len(), 2);

        let bare = list("Results below.\n\n[\n  {\"id\": 1},\n  {\"id\": 2},\n  {\"id\": 3}\n]\n");
        assert_eq!(bare.kind, AnswerListKind::Json);
        assert_eq!(bare.listed(), 3);

        let whole = list("{\"leads\": [{\"name\": \"Dana\"}], \"total\": 1}");
        assert_eq!(whole.kind, AnswerListKind::Json);
        assert_eq!(whole.listed(), 1);

        assert_eq!(
            nothing("Output:\n\n```json\n[\n  {\"name\": \"Acme\"},\n  ...\n]\n```\n"),
            NoAnswerList::InvalidJson
        );
        assert_eq!(
            nothing("The error was:\n\n```json\n{\"error\": \"bad filter\", \"rows\": [{\"name\": \"Acme\"}]}\n```\n"),
            NoAnswerList::QuotedError
        );
        assert_eq!(
            nothing("The API replied:\n\n```json\n{\"error\": \"bad filter\", \"rows\": [{\"name\": \"Acme\"}]}\n```\n"),
            NoAnswerList::QuotedError
        );
    }

    #[test]
    fn csv_is_read_with_quoted_cells_and_without_its_header() {
        let read = list("The accounts:\n\n```csv\naccount,segment,city\n\"Acme, Inc.\",Enterprise,\"Chicago, IL\"\nGlobex,SMB,Boston\n```\n");
        assert_eq!(read.kind, AnswerListKind::CsvBlock);
        assert_eq!(read.records.len(), 2);
        assert_eq!(value(&read.records[0], "account"), "Acme, Inc.");
        assert_eq!(value(&read.records[0], "city"), "Chicago, IL");
    }

    #[test]
    fn blocks_of_labelled_lines_are_one_item_each() {
        let read = list("Here are the accounts.\n\nName: Acme Corp\nSegment: Enterprise\n\nName: Globex\nSegment: SMB\n");
        assert_eq!(read.kind, AnswerListKind::LabelledBlocks);
        assert_eq!(read.records.len(), 2);
        assert_eq!(value(&read.records[1], "Segment"), "SMB");

        let read = list("The accounts:\n\n**Acme Corp**\n- Segment: Enterprise\n\n**Globex**\n- Segment: SMB\n");
        assert_eq!(read.records[1].name.as_deref(), Some("Globex"));

        let read = list("### 1. Acme Corp\nSegment: Enterprise\n\n### 2. Globex\nSegment: SMB\n");
        assert_eq!(read.records[0].name.as_deref(), Some("Acme Corp"));

        // One block describes the run, not an item.
        assert_eq!(nothing("Summary\n\nTotal accounts: 23\nEnterprise: 14\nStatus: complete\n"), NoAnswerList::Prose);
    }

    #[test]
    fn a_sentence_is_a_list_only_when_its_count_matches_the_names() {
        let read = list("I found three enterprise accounts: Acme Corp, Globex and Initech.");
        assert_eq!(read.kind, AnswerListKind::Sentence);
        assert_eq!(read.records.len(), 3);
        assert_eq!(read.records[2].name.as_deref(), Some("Initech"));

        let read = list("The 2 accounts are: Acme Corp (Enterprise, US) and Corner Bakery (SMB, US). I saved both.");
        assert_eq!(read.records[1].name.as_deref(), Some("Corner Bakery"));
        assert_eq!(read.records[1].fields[0].value, "SMB");

        // A count of people the agent wrote to is not a count of results.
        assert_eq!(
            nothing("I contacted 3 people: Dana, Sam and Kim. The accounts are in the sheet."),
            NoAnswerList::Prose
        );

        assert_eq!(nothing("Campaign list: Globex Holdings, Initech Group and Corner Bakery."), NoAnswerList::Prose);
        assert_eq!(nothing("I found four accounts: Acme Corp, Globex and Initech."), NoAnswerList::Prose);
    }

    #[test]
    fn two_lists_are_joined_only_when_they_are_one_table_in_parts() {
        let read = list("### United States\n\n| Account | Country |\n|---|---|\n| Acme | US |\n\n### Canada\n\n| Account | Country |\n|---|---|\n| Globex | Canada |\n| Hooli | Canada |\n");
        assert_eq!(read.blocks, 2);
        assert_eq!(read.records.len(), 3);
        assert_eq!(read.describe("the agent's answer"), "read 3 items from 2 tables in the agent's answer");

        assert_eq!(
            nothing("Accounts:\n\n| Account | Segment |\n|---|---|\n| Acme | Enterprise |\n\nContacts:\n\n| Contact | Title |\n|---|---|\n| Dana | CFO |\n"),
            NoAnswerList::Several
        );
        // A list of what was left out does not compete with the results.
        let read = list("### Qualified accounts\n\n| Account | Segment |\n|---|---|\n| Acme | Enterprise |\n\n### Excluded\n\n| Account | Segment |\n|---|---|\n| Corner Bakery | SMB |\n");
        assert_eq!(read.records.len(), 1);
    }

    #[test]
    fn a_stated_count_smaller_than_the_list_stops_the_reading() {
        assert_eq!(
            nothing("Found 2 customers:\n\n- Acme Corp — active\n- Globex — active\n- Hooli — active\n"),
            NoAnswerList::CountMismatch { stated: 2, listed: 3 }
        );
    }

    #[test]
    fn an_answer_over_the_limit_is_not_read() {
        let mut text = String::from("Here are the accounts:\n\n| Account | Segment |\n|---|---|\n");
        while text.len() <= ANSWER_TEXT_LIMIT {
            text.push_str("| Acme Corp | Enterprise |\n");
        }
        assert_eq!(nothing(&text), NoAnswerList::TooLong);
        assert!(NoAnswerList::TooLong.reason().contains("200,000 characters"));
    }
}
