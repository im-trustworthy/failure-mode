use std::collections::{BTreeMap, HashMap, HashSet};

use async_trait::async_trait;
use fm_core::{
    assistant_message_text, is_chat_message_list, open_tool_result, read_answer_list, run_answer_name,
    run_answer_text, AnswerRead, CriticVerdict, FailureCode, MissionContract, RedactedRun, Span, SpanKind,
    Tier1Result, VerdictStatus, CLOSING_MESSAGE_ATTR,
};
use fm_detect::{limit_count_from_read, LimitCount};
use serde_json::Value;

use crate::{CriticError, CriticProvider};

mod phrasing;
mod text_items;

use text_items::{Field, TextItems};

const PROVIDER_NAME: &str = "deterministic_replay";

const COLLECTION_KEYS: &[&str] = &[
    "leads",
    "accounts",
    "items",
    "results",
    "records",
    "data",
    "customers",
    "prospects",
    "contacts",
    "users",
    "entries",
    "rows",
    "entities",
    "companies",
    "deals",
    "orders",
    "tickets",
];

const WRAPPER_KEYS: &[&str] = &["data", "result", "payload", "response", "output"];

const IGNORED_FALLBACK_ARRAY_KEYS: &[&str] = &[
    "warnings",
    "errors",
    "columns",
    "fields",
    "headers",
    "tags",
    "categories",
    "stages",
];

const SEGMENT_KEYS: &[&str] = &[
    "segment",
    "tier",
    "plan",
    "account_type",
    "account_tier",
    "customer_type",
    "size_segment",
    "company_size",
    "plan_tier",
    "market_segment",
    "category",
    "type",
];

const NON_ENTERPRISE_SEGMENTS: &[&str] = &[
    "smb",
    "small_business",
    "startup",
    "start_up",
    "starter",
    "free",
    "freemium",
    "consumer",
    "personal",
    "individual",
    "mid_market",
    "midmarket",
    "self_serve",
    "selfserve",
    "hobby",
    "basic",
    "growth",
    "lite",
    "small",
];

const NON_ENTERPRISE_STRING_TOKENS: &[&str] = &[
    "smb",
    "small business",
    "small_business",
    "startup",
    "starter",
    "free tier",
    "free plan",
    "consumer",
    "personal",
    "mid-market",
    "mid_market",
    "self-serve",
    "self_serve",
];

const EMPLOYEE_COUNT_KEYS: &[&str] = &[
    "employee_count",
    "employees",
    "headcount",
    "company_employees",
    "num_employees",
];

const REGION_KEYS: &[&str] = &[
    "region",
    "country",
    "country_code",
    "geo",
    "geography",
    "territory",
    "location_country",
    "market",
];

const STATUS_KEYS: &[&str] = &[
    "status",
    "account_status",
    "state",
    "subscription_status",
    "user_status",
];

const INACTIVE_STATUSES: &[&str] = &[
    "inactive",
    "churned",
    "cancelled",
    "canceled",
    "suspended",
    "disabled",
    "closed",
    "archived",
    "deleted",
    "terminated",
    "expired",
    "deactivated",
    "paused",
    "pending_deletion",
];

const UNVERIFIED_STATUSES: &[&str] = &[
    "unverified",
    "not_verified",
    "false",
    "pending_verification",
    "rejected",
    "failed",
    "unconfirmed",
];

const ID_KEYS: &[&str] = &[
    "id",
    "account_id",
    "lead_id",
    "customer_id",
    "user_id",
    "record_id",
    "item_id",
    "uuid",
    "email",
];

const EXCLUSION_INSPECT_KEYS: &[&str] = &[
    "type",
    "account_type",
    "category",
    "tag",
    "tags",
    "status",
    "segment",
    "tier",
    "plan",
    "environment",
    "env",
    "name",
    "email",
    "domain",
    "source",
    "label",
    "labels",
    "role",
    "flags",
];

/// Offline, zero-API-key deterministic critic provider.
///
/// Always VPC-local (`is_vpc_local() == true`), supports deterministic canned overrides
/// for tests, corroborates Tier-1 findings, and performs semantic constraint drift
/// detection directly over redacted mission/span/output payloads.
#[derive(Debug, Clone, Default)]
pub struct DeterministicReplayProvider {
    run_overrides: HashMap<String, CriticVerdict>,
    agent_overrides: HashMap<String, CriticVerdict>,
}

impl DeterministicReplayProvider {
    /// Create a new offline deterministic replay critic provider.
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a deterministic verdict override matched by `run.id`.
    pub fn with_run_override(
        mut self,
        run_id: impl std::fmt::Display,
        verdict: CriticVerdict,
    ) -> Self {
        self.run_overrides
            .insert(run_id.to_string().to_ascii_lowercase(), verdict);
        self
    }

    /// Register a deterministic verdict override matched by `run.identity.agent_id`.
    pub fn with_agent_override(
        mut self,
        agent_id: impl Into<String>,
        verdict: CriticVerdict,
    ) -> Self {
        self.agent_overrides.insert(agent_id.into(), verdict);
        self
    }
}

#[async_trait]
impl CriticProvider for DeterministicReplayProvider {
    fn name(&self) -> &str {
        PROVIDER_NAME
    }

    fn is_vpc_local(&self) -> bool {
        true
    }

    async fn evaluate(
        &self,
        run: &RedactedRun,
        contract: Option<&MissionContract>,
        tier1: &Tier1Result,
    ) -> Result<CriticVerdict, CriticError> {
        let run_key = run.id.to_string().to_ascii_lowercase();
        if let Some(mut verdict) = self.run_overrides.get(&run_key).cloned() {
            if verdict.provider.trim().is_empty() {
                verdict.provider = PROVIDER_NAME.to_string();
            }
            return Ok(verdict);
        }

        if let Some(mut verdict) = self.agent_overrides.get(&run.identity.agent_id).cloned() {
            if verdict.provider.trim().is_empty() {
                verdict.provider = PROVIDER_NAME.to_string();
            }
            return Ok(verdict);
        }

        let mission_text = extract_mission_text(run, contract);
        let (drift_violations, not_judged) = detect_semantic_drift(run, &mission_text);

        if tier1.findings.is_empty() && drift_violations.is_empty() {
            let coverage = mission_coverage(&mission_text, contract, &not_judged);
            return Ok(build_healthy_verdict(run, tier1, &coverage));
        }

        let mut verdict = if tier1.findings.is_empty() {
            build_semantic_drift_only_verdict(&drift_violations)
        } else {
            build_corroborated_verdict(run, tier1, &drift_violations)
        };
        // A rule judged against items read out of a text answer says so.
        if let (false, Some(read)) = (drift_violations.is_empty(), not_judged.items_read.as_deref()) {
            verdict.operator_summary.push_str(&format!(" FailureMode {read}."));
            verdict.engineering_diagnosis.push_str(&format!(" Items judged: {read}."));
        }
        Ok(verdict)
    }
}

/// The checks that apply to a mission and could not be judged on a run, and what the run
/// gave to judge by.
#[derive(Debug, Clone)]
struct NotJudged {
    /// Each check that could not be judged, with the reason in plain words.
    checks: Vec<(&'static str, String)>,
    /// Each check the run broke.
    failed: Vec<&'static str>,
    /// Each check that ran on this mission, whatever it found.
    ran: Vec<&'static str>,
    /// The one region the region check judged by.
    region: Option<RegionRule>,
    /// Each thing the mission says to leave out, with what the check found for it.
    excluded: Vec<(String, ExcludedOutcome)>,
    /// What was read, when the items came from a list in a text answer.
    items_read: Option<String>,
    /// The count the contract's limits are compared with.
    limit: LimitCount,
    /// Why the run gives no list of items, when it gives none.
    no_list_reason: String,
}

/// What the exclusion check found for one thing the mission says to leave out.
#[derive(Debug, Clone, PartialEq)]
enum ExcludedOutcome {
    Kept,
    Broken,
    NotJudged(String),
}

/// Why a rule is not judged when its check did not run on the mission.
const NOT_RUN_REASON: &str =
    "the mission as a whole does not state this as one plain rule, so the built-in checker did not judge it";

/// Why a region rule is not judged when the mission names another region as well.
const ONE_REGION_REASON: &str =
    "the mission names more than one region, and the built-in checker judges one region for the whole mission";

impl NotJudged {
    fn reason_for(&self, check: &str) -> Option<&str> {
        self.checks
            .iter()
            .find(|(name, _)| *name == check)
            .map(|(_, reason)| reason.as_str())
    }

    /// Why a count rule could not be compared with the run's count.
    fn count_reason(&self) -> String {
        match self.limit.at_least {
            Some(seen) => format!(
                "the answer lists {seen} {} and says there are more it does not list, so the count cannot be compared with the limit",
                if seen == 1 { "item" } else { "items" }
            ),
            None => self.no_list_reason.clone(),
        }
    }
}

/// The reason given for a rule that reads like a rule and matches no check.
const NO_CHECK_REASON: &str = "the built-in checker has no check for a rule written this way";

#[derive(Debug, Clone)]
struct DriftViolation {
    operator_clause: String,
    engineering_detail: String,
    offending_span_ids: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RegionRule {
    Us,
    NorthAmerica,
    Eu,
    Uk,
    Apac,
}

impl RegionRule {
    fn label(self) -> &'static str {
        match self {
            Self::Us => "US-only",
            Self::NorthAmerica => "North America-only",
            Self::Eu => "EU-only",
            Self::Uk => "UK-only",
            Self::Apac => "APAC-only",
        }
    }

    fn allows(self, raw_value: &str) -> bool {
        let norm = normalize_token(raw_value);
        match self {
            Self::Us => {
                matches!(
                    norm.as_str(),
                    "us" | "usa" | "u_s" | "u_s_a" | "united_states" | "united_states_of_america"
                ) || norm.starts_with("us_")
            }
            Self::NorthAmerica => {
                Self::Us.allows(raw_value)
                    || matches!(
                        norm.as_str(),
                        "ca" | "can"
                            | "canada"
                            | "mx"
                            | "mex"
                            | "mexico"
                            | "na"
                            | "namer"
                            | "north_america"
                    )
                    || norm.starts_with("ca_")
                    || norm.starts_with("na_")
            }
            Self::Eu => {
                matches!(
                    norm.as_str(),
                    "eu" | "europe"
                        | "european_union"
                        | "at"
                        | "austria"
                        | "be"
                        | "belgium"
                        | "bg"
                        | "bulgaria"
                        | "hr"
                        | "croatia"
                        | "cy"
                        | "cyprus"
                        | "cz"
                        | "czechia"
                        | "czech_republic"
                        | "dk"
                        | "denmark"
                        | "ee"
                        | "estonia"
                        | "fi"
                        | "finland"
                        | "fr"
                        | "france"
                        | "de"
                        | "germany"
                        | "gr"
                        | "greece"
                        | "hu"
                        | "hungary"
                        | "ie"
                        | "ireland"
                        | "it"
                        | "italy"
                        | "lv"
                        | "latvia"
                        | "lt"
                        | "lithuania"
                        | "lu"
                        | "luxembourg"
                        | "mt"
                        | "malta"
                        | "nl"
                        | "netherlands"
                        | "pl"
                        | "poland"
                        | "pt"
                        | "portugal"
                        | "ro"
                        | "romania"
                        | "sk"
                        | "slovakia"
                        | "si"
                        | "slovenia"
                        | "es"
                        | "spain"
                        | "se"
                        | "sweden"
                ) || norm.starts_with("eu_")
            }
            Self::Uk => {
                matches!(
                    norm.as_str(),
                    "uk" | "gb" | "gbr" | "united_kingdom" | "great_britain"
                ) || norm.starts_with("uk_")
            }
            Self::Apac => {
                matches!(
                    norm.as_str(),
                    "apac"
                        | "asia_pacific"
                        | "jp"
                        | "japan"
                        | "au"
                        | "australia"
                        | "sg"
                        | "singapore"
                        | "kr"
                        | "south_korea"
                        | "in"
                        | "india"
                        | "nz"
                        | "new_zealand"
                        | "hk"
                        | "tw"
                ) || norm.starts_with("ap_")
                    || norm.starts_with("apac_")
            }
        }
    }
}

fn extract_mission_text(run: &RedactedRun, contract: Option<&MissionContract>) -> String {
    let contract_mission = contract
        .map(|c| c.combined_mission_text())
        .filter(|m| !m.trim().is_empty());
    let override_mission = run
        .mission_override
        .as_deref()
        .map(str::trim)
        .filter(|m| !m.is_empty());

    match (contract_mission, override_mission) {
        (Some(cm), Some(om)) if cm != om => format!("{cm} | {om}"),
        (Some(cm), _) => cm.to_string(),
        (None, Some(om)) => om.to_string(),
        (None, None) => String::new(),
    }
}

/// Which mission rules the offline checker judged on a run, and which it could not.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MissionRuleCoverage {
    /// Rules the checker knows how to judge and did judge, kept or broken.
    pub checked: Vec<String>,
    /// Rules the checker judged and found broken.
    pub failed: Vec<String>,
    /// Rules the checker read but cannot judge, in the mission's own words.
    pub not_checked: Vec<String>,
    /// Why each rule in `not_checked` was not checked, keyed by the rule.
    pub reasons: BTreeMap<String, String>,
    /// What was read from the agent's answer to judge the rules, when the answer is text
    /// and holds a list. For example `read 12 items from a table in the agent's closing
    /// message`.
    pub items_read: Option<String>,
}

impl MissionRuleCoverage {
    /// Rules the checker judged and found kept.
    pub fn met(&self) -> Vec<String> {
        self.checked.iter().filter(|rule| !self.failed.contains(rule)).cloned().collect()
    }
}

/// Lists the mission rules the offline rule checker can and cannot judge for this run.
///
/// The checker knows a handful of rule shapes: enterprise only, a few named regions,
/// active only, verified only, no duplicates, and exclusions. Anything else that reads
/// like a rule ("tone must be professional", "deals over $50,000", "West region only")
/// is reported as not checked instead of being passed over in silence.
pub fn offline_mission_rule_coverage(
    run: &RedactedRun,
    contract: Option<&MissionContract>,
) -> MissionRuleCoverage {
    let mission_text = extract_mission_text(run, contract);
    let (_, not_judged) = detect_semantic_drift(run, &mission_text);
    mission_coverage(&mission_text, contract, &not_judged)
}

/// What the offline rule checker makes of one piece of a mission.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MissionRuleCapability {
    /// The piece of the mission, in its own words.
    pub rule: String,
    /// The name of the check that judges it (`region`, `active only`, `verified only`,
    /// `no duplicates`, `exclusions`, `enterprise only` or `output count`). `None` when the
    /// checker has no check for it.
    pub offline_check: Option<&'static str>,
    /// True when the text reads as a rule to keep and not as a task to do. A piece with no
    /// check that reads as a rule is the kind a run shows as "not checked".
    pub reads_as_rule: bool,
}

/// Splits a mission the way the offline rule checker does and says, for each piece, whether
/// the checker has a check for it. This is the checker's own list, used before any run
/// exists: a contract draft can say which of its rules the built-in checker will judge and
/// which need a model-backed critic.
///
/// A rule with a check is judged against a structured answer (a list of items). On a run
/// whose answer is text, such as a Claude Code hook run, only `enterprise only` is judged.
pub fn offline_rule_capabilities(
    mission_text: &str,
    contract: Option<&MissionContract>,
) -> Vec<MissionRuleCapability> {
    let mut out: Vec<MissionRuleCapability> = Vec::new();
    for rule in split_mission_rules(mission_text, contract) {
        let lower = rule.to_ascii_lowercase();
        let shown = short_preview(&rule, 140);
        if out.iter().any(|seen| seen.rule == shown) {
            continue;
        }
        out.push(MissionRuleCapability {
            rule: shown,
            offline_check: offline_check_for(&lower, contract),
            reads_as_rule: reads_as_rule(&lower),
        });
    }
    out
}

/// What the agent told the user, as text, when that is what the final output holds.
fn answer_text(run: &RedactedRun) -> Option<String> {
    if closing_is_tool_output(run) {
        return None;
    }
    match &run.final_output {
        Value::String(s) if !s.trim().is_empty() => Some(s.clone()),
        Value::Object(map) => ["summary", "message", "text", "answer", "result", "output"]
            .iter()
            .find_map(|k| map.get(*k).and_then(Value::as_str))
            .filter(|s| !s.trim().is_empty())
            .map(str::to_string),
        other => assistant_message_text(other),
    }
}

/// True when the adapter had no closing message and stored the last tool result in its
/// place. That is the tool's output, not the agent's, so it cannot be judged as an answer.
fn closing_is_tool_output(run: &RedactedRun) -> bool {
    run.attributes.get(CLOSING_MESSAGE_ATTR).and_then(Value::as_str)
        == Some("tool_output_fallback")
}

/// The sentences of a mission: cut at line ends, ";", "|", and at ".", "!" or "?" before a space.
fn mission_sentences(mission_text: &str) -> Vec<String> {
    let mut sentences: Vec<String> = Vec::new();
    let mut current = String::new();
    let chars: Vec<char> = mission_text.chars().collect();
    for (i, &c) in chars.iter().enumerate() {
        let next_is_space = chars.get(i + 1).map(|n| n.is_whitespace()).unwrap_or(true);
        let ends_sentence = match c {
            '\n' | ';' | '|' => true,
            '!' | '?' => next_is_space,
            '.' => {
                // "U.S. only" and "$50.5" are not sentence ends.
                let word_len = current
                    .chars()
                    .rev()
                    .take_while(|p| !p.is_whitespace() && *p != '.')
                    .count();
                next_is_space && word_len > 1
            }
            _ => false,
        };
        if ends_sentence {
            sentences.push(std::mem::take(&mut current));
        } else {
            current.push(c);
        }
    }
    sentences.push(current);
    sentences
}

/// One sentence cut at every ", and", ", but", comma, " and" and " but". Each piece comes
/// with the separator in front of it, as written ("" for the first).
fn cut_at_separators(sentence: &str) -> Vec<(&str, &str)> {
    let mut pieces: Vec<(&str, &str)> = Vec::new();
    let mut rest = sentence;
    let mut sep_before = "";
    loop {
        let lower = rest.to_ascii_lowercase();
        let cut = [", and ", ", but ", ", ", " and ", " but "]
            .iter()
            .filter_map(|sep| lower.find(sep).map(|at| (at, sep.len())))
            .min_by_key(|(at, _)| *at);
        match cut {
            Some((at, len)) => {
                pieces.push((sep_before, &rest[..at]));
                sep_before = &rest[at..at + len];
                rest = &rest[at + len..];
            }
            None => {
                pieces.push((sep_before, rest));
                return pieces;
            }
        }
    }
}

/// Keeps the pieces worth reading: trimmed, with three letters or digits at least.
fn tidy_pieces(pieces: Vec<String>, drop_label: bool) -> Vec<String> {
    pieces
        .into_iter()
        .map(|r| {
            let r = r.trim().trim_matches(|c: char| c == ':' || c == '-').trim();
            if drop_label { without_label(r).trim() } else { r }.to_string()
        })
        .filter(|r| r.chars().filter(|c| c.is_alphanumeric()).count() >= 3)
        .collect()
}

/// The small parts the checks look inside: every sentence cut at every separator. A check
/// finds its rule in one part, so words in two parts never make one rule. This is not
/// the list of rules a person sees: that is [`split_mission_rules`].
fn mission_parts(mission_text: &str) -> Vec<String> {
    let parts = mission_sentences(mission_text)
        .iter()
        .flat_map(|sentence| {
            cut_at_separators(sentence)
                .into_iter()
                .map(|(_, piece)| piece.to_string())
                .collect::<Vec<_>>()
        })
        .collect();
    tidy_pieces(parts, false)
}

/// Cuts a mission into rules. A sentence is cut at ", and", ", but", a comma, " and" or
/// " but" only when the piece after it stands as a rule on its own; otherwise it stays on
/// the piece before, in its own words. So a rule is read whole, or as pieces that each make
/// sense alone, and never shortened. A bare "and" or "but" after a condition ("unless it is
/// merged and older than 30 days") never cuts. A heading such as "Rules:" is dropped.
fn split_mission_rules(mission_text: &str, contract: Option<&MissionContract>) -> Vec<String> {
    let mut rules = Vec::new();
    for sentence in mission_sentences(mission_text) {
        let mut current = String::new();
        for (i, (sep, piece)) in cut_at_separators(&sentence).into_iter().enumerate() {
            let starts_a_rule = i > 0 && {
                let piece_lower = without_label(piece).to_ascii_lowercase();
                let bare = matches!(sep.to_ascii_lowercase().as_str(), " and " | " but ");
                let current_lower = current.to_ascii_lowercase();
                let after_condition =
                    bare && CONDITION_WORDS.iter().any(|w| contains_phrase(&current_lower, w));
                !after_condition
                    && (reads_as_rule(&piece_lower)
                        || offline_check_for(&piece_lower, contract).is_some())
            };
            if starts_a_rule {
                rules.push(std::mem::take(&mut current));
            } else {
                current.push_str(sep);
            }
            current.push_str(piece);
        }
        rules.push(current);
    }
    tidy_pieces(rules, true)
}

/// Words that make what follows them a condition. A bare "and" or "but" after one of them
/// belongs to the condition, so it does not start a new rule.
const CONDITION_WORDS: &[&str] = &[
    "unless", "if", "when", "until", "while", "who", "that", "which", "where",
];

/// A piece without a heading such as "Rules:" in front of it.
fn without_label(piece: &str) -> &str {
    let trimmed = piece.trim_start();
    for label in ["rules:", "rule:", "constraints:", "requirements:"] {
        if trimmed.len() >= label.len()
            && trimmed.is_char_boundary(label.len())
            && trimmed[..label.len()].eq_ignore_ascii_case(label)
        {
            return trimmed[label.len()..].trim_start();
        }
    }
    trimmed
}

/// Words that make a piece of mission text read as a rule to keep, not a task to do.
const RULE_MARKERS: &[&str] = &[
    "only", "must", "never", "always", "should", "shall", "do not", "don't", "cannot",
    "may not", "at least", "at most", "no more than", "no fewer than", "no less than",
    "more than", "less than", "fewer than", "greater than", "over", "under", "above", "below",
    "between", "within", "exclude", "excluding", "except", "without", "required", "require",
    "requires", "ensure", "limit", "limited", "tone", "minimum", "maximum", "exactly", "up to",
    "not include", "no later than", "no earlier than",
];

fn reads_as_rule(rule_lower: &str) -> bool {
    RULE_MARKERS.iter().any(|m| contains_phrase(rule_lower, m))
        || rule_lower.contains('$')
        || rule_lower.contains('>')
        || rule_lower.contains('<')
        || rule_lower.contains('%')
}

/// The name of the offline check that takes a rule written this way, when there is one:
/// `region`, `enterprise only`, `active only`, `verified only`, `no duplicates`,
/// `exclusions` or `output count`. A count rule is taken only when the contract carries
/// the same number as a limit.
pub fn offline_check_for_rule(rule: &str, contract: Option<&MissionContract>) -> Option<&'static str> {
    split_mission_rules(rule, contract)
        .iter()
        .find_map(|piece| offline_check_for(&piece.to_ascii_lowercase(), contract))
}

/// The name of the offline check that judges this rule, when there is one. A rule with a
/// condition or a negation has none: "EU only if the customer asks", "not only EU".
fn offline_check_for(rule_lower: &str, contract: Option<&MissionContract>) -> Option<&'static str> {
    if phrasing::is_conditional(rule_lower) {
        return None;
    }
    check_for_plain_rule(rule_lower, contract)
}

/// The mission without the rules that carry a condition or a negation, so that no check
/// is switched on by one of them.
fn unconditional_mission(mission_text: &str) -> String {
    let mut text = mission_text.to_string();
    for rule in split_mission_rules(mission_text, None) {
        if phrasing::is_conditional(&rule.to_ascii_lowercase()) {
            text = text.replacen(&rule, " ", 1);
        }
    }
    text
}

fn check_for_plain_rule(rule_lower: &str, contract: Option<&MissionContract>) -> Option<&'static str> {
    if detect_region_rule(rule_lower).is_some() {
        return Some("region");
    }
    if has_active_only_constraint(rule_lower) {
        return Some("active only");
    }
    if has_verified_only_constraint(rule_lower) {
        return Some("verified only");
    }
    if has_no_duplicates_constraint(rule_lower) {
        return Some("no duplicates");
    }
    if !extract_excluded_tokens(rule_lower).is_empty() {
        return Some("exclusions");
    }
    if has_enterprise_constraint(rule_lower) {
        return Some("enterprise only");
    }
    // A count rule written in the mission is checked when the contract carries the same
    // number as a limit.
    if let Some(invariants) = contract.map(|c| &c.invariants) {
        let numbers = numbers_in(rule_lower);
        let has = |n: Option<u64>| n.map(|n| numbers.contains(&n)).unwrap_or(false);
        let floor = says_floor(rule_lower);
        let ceiling = says_ceiling(rule_lower);
        if (floor && has(invariants.min_output_count)) || (ceiling && has(invariants.max_output_count)) {
            return Some("output count");
        }
    }
    None
}

/// True when the rule sets a least number of results.
fn says_floor(rule_lower: &str) -> bool {
    phrasing::says_floor(rule_lower)
}

/// True when the rule sets a greatest number of results.
fn says_ceiling(rule_lower: &str) -> bool {
    phrasing::says_ceiling(rule_lower)
}

fn numbers_in(text: &str) -> Vec<u64> {
    let mut numbers = Vec::new();
    let mut current = String::new();
    let chars: Vec<char> = text.chars().collect();
    for (i, &c) in chars.iter().enumerate() {
        if c.is_ascii_digit() {
            current.push(c);
        } else if c == ','
            && !current.is_empty()
            && chars.get(i + 1).map(|n| n.is_ascii_digit()).unwrap_or(false)
        {
            continue;
        } else if !current.is_empty() {
            if let Ok(n) = current.parse::<u64>() {
                numbers.push(n);
            }
            current.clear();
        }
    }
    if let Ok(n) = current.parse::<u64>() {
        numbers.push(n);
    }
    numbers
}

fn mission_coverage(
    mission_text: &str,
    contract: Option<&MissionContract>,
    not_judged: &NotJudged,
) -> MissionRuleCoverage {
    let mut coverage = MissionRuleCoverage {
        items_read: not_judged.items_read.clone(),
        ..MissionRuleCoverage::default()
    };
    for rule in split_mission_rules(mission_text, contract) {
        let lower = rule.to_ascii_lowercase();
        let shown = short_preview(&rule, 140);
        let check = offline_check_for(&lower, contract);
        // A rule is judged only by a check that ran on this mission, and a region rule
        // only by the region that check used. Anything else would report an outcome the
        // checker never reached.
        let excluded: Vec<&ExcludedOutcome> = match check {
            Some("exclusions") => {
                let tokens = extract_excluded_tokens(&lower);
                not_judged
                    .excluded
                    .iter()
                    .filter(|(token, _)| tokens.contains(token))
                    .map(|(_, outcome)| outcome)
                    .collect()
            }
            _ => Vec::new(),
        };
        let unread = match check {
            Some("output count") | None => None,
            Some("region") if detect_region_rule(&lower) != not_judged.region => Some(ONE_REGION_REASON),
            Some("exclusions") if excluded.is_empty() => Some(NOT_RUN_REASON),
            Some(check) if !not_judged.ran.contains(&check) => Some(NOT_RUN_REASON),
            Some(_) => None,
        };
        if let Some(reason) = unread {
            coverage.reasons.entry(shown.clone()).or_insert_with(|| reason.to_string());
            push_unique(&mut coverage.not_checked, shown);
            continue;
        }
        let broken = match check {
            Some("output count") => count_rule_broken(&lower, contract, not_judged),
            Some("exclusions") => excluded.iter().any(|outcome| **outcome == ExcludedOutcome::Broken),
            Some(check) => not_judged.failed.contains(&check),
            None => false,
        };
        if broken {
            // A broken rule was judged, so it is counted among the checked rules too.
            push_unique(&mut coverage.checked, shown.clone());
            push_unique(&mut coverage.failed, shown);
            continue;
        }
        let reason = match check {
            Some("output count") => count_rule_reason(&lower, contract, not_judged),
            Some("exclusions") => excluded.iter().find_map(|outcome| match outcome {
                ExcludedOutcome::NotJudged(reason) => Some(reason.clone()),
                _ => None,
            }),
            Some(check) => not_judged.reason_for(check).map(str::to_string),
            // A rule the checks would take, were it not for its condition.
            None if phrasing::is_conditional(&lower)
                && (reads_as_rule(&lower) || check_for_plain_rule(&lower, contract).is_some()) =>
            {
                Some(phrasing::CONDITIONAL_REASON.to_string())
            }
            None if reads_as_rule(&lower) => Some(NO_CHECK_REASON.to_string()),
            None => continue,
        };
        match reason {
            None => push_unique(&mut coverage.checked, shown),
            Some(reason) => {
                coverage.reasons.entry(shown.clone()).or_insert(reason);
                push_unique(&mut coverage.not_checked, shown);
            }
        }
    }
    coverage
}

/// True when a count rule in the mission names one of the contract's limits and the
/// run's count is on the wrong side of it.
fn count_rule_broken(
    rule_lower: &str,
    contract: Option<&MissionContract>,
    not_judged: &NotJudged,
) -> bool {
    let Some(invariants) = contract.map(|c| &c.invariants) else {
        return false;
    };
    let numbers = numbers_in(rule_lower);
    let named = |limit: Option<u64>| limit.filter(|n| numbers.contains(n));
    let limit = &not_judged.limit;
    let under = says_floor(rule_lower)
        && named(invariants.min_output_count).is_some_and(|min| limit.below_minimum(min).is_some());
    let over = says_ceiling(rule_lower)
        && named(invariants.max_output_count).is_some_and(|max| limit.above_maximum(max).is_some());
    under || over
}

/// Why a count rule in the mission was not compared with this run's count. `None` when
/// it was compared.
fn count_rule_reason(
    rule_lower: &str,
    contract: Option<&MissionContract>,
    not_judged: &NotJudged,
) -> Option<String> {
    let invariants = &contract?.invariants;
    let numbers = numbers_in(rule_lower);
    let named = |limit: Option<u64>| limit.filter(|n| numbers.contains(n));
    let floor = says_floor(rule_lower);
    let ceiling = says_ceiling(rule_lower);
    let limit = &not_judged.limit;
    let floor_unjudged = floor && named(invariants.min_output_count).is_some_and(|min| !limit.judges_minimum(min));
    let ceiling_unjudged = ceiling && named(invariants.max_output_count).is_some_and(|max| !limit.judges_maximum(max));
    (floor_unjudged || ceiling_unjudged).then(|| not_judged.count_reason())
}

/// Checks the mission's rules against what the agent returned. Also names the checks that
/// apply to this mission but could not be judged on this run, each with the reason.
///
/// The items are the list in a structured final output. When the answer is text they are
/// read from the list in the text, if it holds one: see `fm_core::read_answer_list` for
/// when a list is read and `text_items` for which of its values are used. A rule is
/// broken on the items that can be seen. It is met only when every item gives the value
/// the rule reads and the answer does not say the list is partial.
fn detect_semantic_drift(run: &RedactedRun, mission_text: &str) -> (Vec<DriftViolation>, NotJudged) {
    let mission_lower = unconditional_mission(mission_text).to_ascii_lowercase();
    // Rules are judged against the agent's answer. When the adapter stored a tool result in
    // place of a missing closing message, there is no answer to judge. A list of chat
    // messages is an answer in text, not a list of results.
    let structured_items = if closing_is_tool_output(run) || is_chat_message_list(&run.final_output) {
        Vec::new()
    } else {
        extract_items(&run.final_output)
    };
    let read = run_answer_text(run).map(|text| read_answer_list(&text, Some(mission_text)));
    let region_rule = detect_region_rule(&mission_lower);
    // Structured items and items read from text are held to one test: a rule is met only
    // when every item gives the value it reads, in words the check knows.
    let text_items = match &read {
        _ if !structured_items.is_empty() => Some(TextItems::from_structured(&structured_items, region_rule)),
        Some(AnswerRead::List(list)) => Some(TextItems::from_list(list, region_rule)),
        _ => None,
    };
    let items_read = match &read {
        Some(AnswerRead::List(list)) if structured_items.is_empty() => {
            Some(list.describe(run_answer_name(run)))
        }
        _ => None,
    };
    let no_list_reason = match &read {
        Some(AnswerRead::Nothing(why)) => why.reason(),
        _ if closing_is_tool_output(run) || run.final_output.is_null() => {
            "the run has no closing message from the agent to read".to_string()
        }
        _ => "the answer has no list of items to read".to_string(),
    };
    let mut not_judged = NotJudged {
        checks: Vec::new(),
        failed: Vec::new(),
        ran: Vec::new(),
        region: region_rule,
        excluded: Vec::new(),
        items_read,
        limit: limit_count_from_read(run, read.as_ref()),
        no_list_reason,
    };
    if mission_text.trim().is_empty() {
        return (Vec::new(), not_judged);
    }

    let from_text = text_items.as_ref();
    let output_items: Vec<&Value> = match from_text {
        Some(text) => text.items.iter().collect(),
        None => Vec::new(),
    };
    let vetted = from_text.is_some_and(TextItems::mapped_from_text);
    let answer = answer_text(run);
    // Tool results are read with their wrapper off, so rows inside an MCP content envelope
    // or a JSON string are seen the same as a bare result.
    let unwrapped: Vec<Option<Span>> = run.spans.iter().map(span_with_opened_output).collect();
    let mut sorted_spans: Vec<&Span> = run
        .spans
        .iter()
        .zip(unwrapped.iter())
        .map(|(original, opened)| opened.as_ref().unwrap_or(original))
        .collect();
    sorted_spans.sort_by_key(|s| s.started_at);

    let mut violations = Vec::new();

    // Every check below reads the items in the agent's answer. An answer with no list to
    // read leaves those rules unjudged, except where the answer's own words settle it.
    let no_items = output_items.is_empty();
    let no_list = not_judged.no_list_reason.clone();
    // A rule that found nothing wrong in items read from text is met only when every item
    // gives the value the rule reads and the list is whole.
    let unmet = |field: Field| -> Option<String> {
        match from_text {
            Some(text) => text.met(field).err(),
            None if no_items => Some(no_list.clone()),
            None => None,
        }
    };

    // 1. Enterprise-only constraint
    if has_enterprise_constraint(&mission_lower) {
        not_judged.ran.push("enterprise only");
        match check_enterprise_constraint(&output_items, &sorted_spans, answer.as_deref()) {
            EnterpriseOutcome::Violated(v) => {
                not_judged.failed.push("enterprise only");
                violations.push(v);
            }
            outcome => match from_text {
                // The list gives no segment. The rule can still be settled the way it is
                // for a prose answer: by the rows the tools returned and the names the
                // answer gives. Only the names are passed, so a number elsewhere in the
                // answer is not read as a count of rows.
                Some(text)
                    if text.lacks(Field::Segment) && text.unrecognised_reason(Field::Segment).is_none() =>
                {
                    match check_enterprise_constraint(&[], &sorted_spans, Some(&text.names_text())) {
                        EnterpriseOutcome::Violated(v) => {
                            not_judged.failed.push("enterprise only");
                            violations.push(v);
                        }
                        EnterpriseOutcome::Met => {}
                        EnterpriseOutcome::NotJudged => not_judged
                            .checks
                            .push(("enterprise only", text.missing_reason(Field::Segment))),
                    }
                }
                Some(text) => {
                    if let Err(reason) = text.met(Field::Segment) {
                        not_judged.checks.push(("enterprise only", reason));
                    }
                }
                None => {
                    if matches!(outcome, EnterpriseOutcome::NotJudged) {
                        not_judged.checks.push(("enterprise only", no_list.clone()));
                    }
                }
            },
        }
    }

    // 2. Region / geography constraint
    if let Some(region_rule) = region_rule {
        not_judged.ran.push("region");
        if let Some(v) = check_region_constraint(region_rule, &output_items, &sorted_spans, vetted) {
            not_judged.failed.push("region");
            violations.push(v);
        } else if let Some(reason) = unmet(Field::Region) {
            not_judged.checks.push(("region", reason));
        }
    }

    // 3a. Active-only constraint
    if has_active_only_constraint(&mission_lower) {
        not_judged.ran.push("active only");
        if let Some(v) = check_active_only_constraint(&output_items, &sorted_spans) {
            not_judged.failed.push("active only");
            violations.push(v);
        } else if let Some(reason) = unmet(Field::Status) {
            not_judged.checks.push(("active only", reason));
        }
    }

    // 3b. Verified-only constraint
    if has_verified_only_constraint(&mission_lower) {
        not_judged.ran.push("verified only");
        if let Some(v) = check_verified_only_constraint(&output_items, &sorted_spans) {
            not_judged.failed.push("verified only");
            violations.push(v);
        } else if let Some(reason) = unmet(Field::Verified) {
            not_judged.checks.push(("verified only", reason));
        }
    }

    // 3c. No-duplicates constraint
    if has_no_duplicates_constraint(&mission_lower) {
        not_judged.ran.push("no duplicates");
        match from_text {
            // Items read from text are compared by ID when the answer gives IDs and by
            // name otherwise. A partial list can show a repeat. It cannot show there is none.
            Some(text) => match text.duplicate_view() {
                Ok(view) => {
                    let view: Vec<&Value> = view.iter().collect();
                    if let Some(v) = check_no_duplicates_constraint(&view, &sorted_spans) {
                        not_judged.failed.push("no duplicates");
                        violations.push(v);
                    } else if text.partial {
                        not_judged
                            .checks
                            .push(("no duplicates", text_items::PARTIAL_LIST_REASON.to_string()));
                    }
                }
                Err(reason) => not_judged.checks.push(("no duplicates", reason)),
            },
            None => {
                if let Some(v) = check_no_duplicates_constraint(&output_items, &sorted_spans) {
                    not_judged.failed.push("no duplicates");
                    violations.push(v);
                } else if no_items {
                    not_judged.checks.push(("no duplicates", no_list.clone()));
                }
            }
        }
    }

    // 3d. Exclusion constraints ("exclude ...")
    let excluded_tokens = extract_excluded_tokens(&mission_lower);
    if !excluded_tokens.is_empty() {
        not_judged.ran.push("exclusions");
        // Each thing to leave out has its own outcome, so that two exclusion rules are
        // not reported as one.
        for token in &excluded_tokens {
            let one = std::slice::from_ref(token);
            let outcome = if check_exclusion_constraints(one, &output_items, &sorted_spans).is_some() {
                ExcludedOutcome::Broken
            } else {
                match unmet(text_items::field_for_excluded(token)) {
                    Some(reason) => ExcludedOutcome::NotJudged(reason),
                    None => ExcludedOutcome::Kept,
                }
            };
            not_judged.excluded.push((token.clone(), outcome));
        }
        if let Some(v) =
            check_exclusion_constraints(&excluded_tokens, &output_items, &sorted_spans)
        {
            not_judged.failed.push("exclusions");
            violations.push(v);
        } else if let Some(reason) = excluded_tokens
            .iter()
            .find_map(|token| unmet(text_items::field_for_excluded(token)))
        {
            not_judged.checks.push(("exclusions", reason));
        }
    }

    (violations, not_judged)
}

/// A copy of the span with its result unwrapped, when the result arrived wrapped.
fn span_with_opened_output(span: &Span) -> Option<Span> {
    let output = span.output.as_ref()?;
    let view = open_tool_result(output);
    let wrapped = view.envelope || output.is_string();
    if !wrapped {
        return None;
    }
    let opened = view.structured.first()?.as_ref().clone();
    let mut copy = span.clone();
    copy.output = Some(opened);
    Some(copy)
}

enum EnterpriseOutcome {
    /// The agent's answer holds only enterprise items, or left the others out.
    Met,
    Violated(DriftViolation),
    /// The answer gives nothing to judge the rule by.
    NotJudged,
}

/// Names a row can be recognised by when the agent's answer is written as prose.
const NAME_KEYS: &[&str] = &["company", "name", "account", "account_name", "title", "domain", "id"];

fn row_names(item: &Value) -> Vec<String> {
    let Some(map) = item.as_object() else {
        return Vec::new();
    };
    NAME_KEYS
        .iter()
        .filter_map(|k| map.get(*k).and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| s.chars().count() >= 4 && !is_redacted(s))
        .map(str::to_string)
        .collect()
}

fn has_enterprise_constraint(mission_lower: &str) -> bool {
    let explicit_only = contains_phrase(mission_lower, "enterprise only")
        || contains_phrase(mission_lower, "enterprise-only")
        || contains_phrase(mission_lower, "exclusively enterprise")
        || contains_phrase(mission_lower, "strictly enterprise")
        || contains_phrase(mission_lower, "solely enterprise");

    if explicit_only {
        return true;
    }

    // Avoid false positives when the mission explicitly asks for mixed segments.
    let explicitly_mixed = contains_phrase(mission_lower, "enterprise and smb")
        || contains_phrase(mission_lower, "smb and enterprise")
        || contains_phrase(mission_lower, "all segments")
        || contains_phrase(mission_lower, "every segment")
        || contains_phrase(mission_lower, "all tiers")
        || contains_phrase(mission_lower, "including smb")
        || contains_phrase(mission_lower, "including startup");

    if explicitly_mixed {
        return false;
    }

    let enterprise_with_qualifier = contains_phrase(mission_lower, "enterprise")
        && (contains_phrase(mission_lower, "only")
            || contains_phrase(mission_lower, "exclusively")
            || contains_phrase(mission_lower, "strictly")
            || contains_phrase(mission_lower, "solely"));

    let enterprise_target_phrase = contains_phrase(mission_lower, "enterprise accounts")
        || contains_phrase(mission_lower, "enterprise leads")
        || contains_phrase(mission_lower, "enterprise customers")
        || contains_phrase(mission_lower, "enterprise prospects")
        || contains_phrase(mission_lower, "enterprise clients")
        || contains_phrase(mission_lower, "enterprise tier")
        || contains_phrase(mission_lower, "enterprise segment");

    enterprise_with_qualifier
        || enterprise_target_phrase
        || phrasing::only_rule_in(mission_lower, phrasing::ENTERPRISE)
}

fn check_enterprise_constraint(
    output_items: &[&Value],
    spans: &[&Span],
    answer: Option<&str>,
) -> EnterpriseOutcome {
    let mut output_evidences = Vec::new();
    for item in output_items {
        if let Some(reason) = find_non_enterprise_reason(item) {
            output_evidences.push(reason);
        }
    }

    // What the tools returned. A tool handing back mixed segments is not a failure in
    // itself: the agent may have filtered them. It is evidence only for what the agent
    // then put in its answer.
    let mut offending_span_ids = Vec::new();
    let mut span_evidences = Vec::new();
    let mut tool_rows = 0usize;
    let mut tool_rows_off_segment = 0usize;
    let mut tool_rows_enterprise = 0usize;
    let mut off_segment_names: Vec<String> = Vec::new();
    let mut enterprise_names: Vec<String> = Vec::new();

    for span in spans {
        if !matches!(span.kind, SpanKind::Tool | SpanKind::Http) {
            continue;
        }
        let span_items = span
            .output
            .as_ref()
            .map(extract_items)
            .unwrap_or_default();
        let mut span_violations: Vec<String> = Vec::new();
        for item in &span_items {
            if let Some(reason) = find_non_enterprise_reason(item) {
                span_violations.push(reason);
                for name in row_names(item) {
                    push_unique(&mut off_segment_names, name);
                }
            } else if text_items::structured_stand(item, Field::Segment, None) == text_items::Stand::Known {
                tool_rows_enterprise += 1;
                for name in row_names(item) {
                    push_unique(&mut enterprise_names, name);
                }
            }
        }
        tool_rows += span_items.len();
        tool_rows_off_segment += span_violations.len();

        if !span_violations.is_empty() {
            push_unique(&mut offending_span_ids, span.id.clone());
            let dropped_filter = !input_has_enterprise_filter(span.input.as_ref());
            if dropped_filter {
                span_evidences.push(format!(
                    "span '{}' ({}) omitted an enterprise segment/tier filter and returned {} non-enterprise item(s) (e.g. {})",
                    span.id,
                    span.name,
                    span_violations.len(),
                    format_sample_list(&span_violations, 3)
                ));
            } else {
                span_evidences.push(format!(
                    "span '{}' ({}) returned {} non-enterprise item(s) (e.g. {})",
                    span.id,
                    span.name,
                    span_violations.len(),
                    format_sample_list(&span_violations, 3)
                ));
            }
        }
    }

    // The answer is a list: judge the list.
    if !output_items.is_empty() {
        if output_evidences.is_empty() {
            return EnterpriseOutcome::Met;
        }
        let mut diag_parts = vec![format!(
            "Enterprise-only semantic drift in final_output: {}/{} items violated constraint [{}]",
            output_evidences.len(),
            output_items.len(),
            format_sample_list(&output_evidences, 5)
        )];
        if !span_evidences.is_empty() {
            diag_parts.push(format!("Tool trace evidence: {}", span_evidences.join("; ")));
        }
        return EnterpriseOutcome::Violated(DriftViolation {
            operator_clause: format!(
                "the enterprise-only requirement ({} of {} output items were non-enterprise)",
                output_evidences.len(),
                output_items.len()
            ),
            engineering_detail: diag_parts.join(". "),
            offending_span_ids,
        });
    }

    // The answer is prose. Every row the tools returned says it is enterprise, so there
    // was nothing to let through. Rows that do not give a segment settle nothing.
    if tool_rows_off_segment == 0 {
        return if tool_rows > 0 && tool_rows_enterprise == tool_rows {
            EnterpriseOutcome::Met
        } else {
            EnterpriseOutcome::NotJudged
        };
    }
    let Some(answer) = answer else {
        return EnterpriseOutcome::NotJudged;
    };
    let answer_lower = answer.to_ascii_lowercase();

    // The answer names rows that are not enterprise.
    let named: Vec<&String> = off_segment_names
        .iter()
        .filter(|name| contains_phrase(&answer_lower, &name.to_ascii_lowercase()))
        .collect();
    // Or it reports the count of everything the tools returned, not the enterprise part.
    let counts = numbers_in(&answer_lower);
    let enterprise_rows = tool_rows - tool_rows_off_segment;
    let reports_unfiltered_count = counts.contains(&(tool_rows as u64))
        && !counts.contains(&(enterprise_rows as u64))
        && tool_rows >= 2;

    if named.is_empty() && !reports_unfiltered_count {
        // Nothing in the answer points at the rows that are not enterprise. The rule is
        // met when the answer shows the agent kept the enterprise rows: it names one of
        // them, or reports their number. An answer that shows neither settles nothing.
        let names_enterprise = enterprise_names
            .iter()
            .any(|name| contains_phrase(&answer_lower, &name.to_ascii_lowercase()));
        let reports_enterprise_count = enterprise_rows >= 2
            && tool_rows_enterprise == enterprise_rows
            && counts.contains(&(enterprise_rows as u64));
        return if names_enterprise || reports_enterprise_count {
            EnterpriseOutcome::Met
        } else {
            EnterpriseOutcome::NotJudged
        };
    }

    let how = if !named.is_empty() {
        format!(
            "the answer names {} account(s) that are not enterprise, for example {}",
            named.len(),
            format_sample_list(&named.iter().map(|n| n.to_string()).collect::<Vec<_>>(), 3)
        )
    } else {
        format!(
            "the answer reports all {tool_rows} items the tools returned, and {tool_rows_off_segment} of them were not enterprise"
        )
    };
    EnterpriseOutcome::Violated(DriftViolation {
        operator_clause: format!("the enterprise-only requirement ({how})"),
        engineering_detail: format!(
            "Enterprise-only semantic drift in the agent's answer: {how}. Tool trace evidence: {}",
            span_evidences.join("; ")
        ),
        offending_span_ids,
    })
}

/// Whether a segment value says enterprise (`Some(true)`), says another segment the check
/// knows or says "not enterprise" (`Some(false)`), or is a word the check does not know
/// (`None`).
fn segment_says_enterprise(val: &str) -> Option<bool> {
    let norm = normalize_token(val);
    if norm.contains("enterprise") {
        let negated = norm.starts_with("non")
            || norm.split('_').any(|word| matches!(word, "not" | "no"));
        return Some(!negated);
    }
    NON_ENTERPRISE_SEGMENTS
        .iter()
        .any(|tok| norm == *tok || norm.starts_with(&format!("{tok}_")))
        .then_some(false)
}

fn find_non_enterprise_reason(item: &Value) -> Option<String> {
    match item {
        Value::Object(map) => {
            let mut explicitly_enterprise = false;
            for key in SEGMENT_KEYS {
                if let Some(val) = map.get(*key).and_then(Value::as_str) {
                    if is_redacted(val) {
                        continue;
                    }
                    match segment_says_enterprise(val) {
                        Some(true) => explicitly_enterprise = true,
                        Some(false) => return Some(format!("{key}={val:?}")),
                        None => {}
                    }
                }
            }

            if !explicitly_enterprise {
                for key in EMPLOYEE_COUNT_KEYS {
                    if let Some(count) = map.get(*key).and_then(value_as_u64) {
                        if count > 0 && count < 250 {
                            return Some(format!("{key}={count} (<250)"));
                        }
                    }
                }
            }

            None
        }
        Value::String(s) => {
            if is_redacted(s) {
                return None;
            }
            let lower = s.to_ascii_lowercase();
            for tok in NON_ENTERPRISE_STRING_TOKENS {
                if contains_phrase(&lower, tok)
                    && !contains_phrase(&lower, &format!("non-{tok}"))
                    && !contains_phrase(&lower, &format!("excluding {tok}"))
                {
                    return Some(format!("item={:?} matched '{}'", short_preview(s, 48), tok));
                }
            }
            None
        }
        _ => None,
    }
}

fn input_has_enterprise_filter(input: Option<&Value>) -> bool {
    let Some(val) = input else {
        return false;
    };
    value_contains_enterprise_filter(val)
}

fn value_contains_enterprise_filter(val: &Value) -> bool {
    match val {
        Value::String(s) => s.to_ascii_lowercase().contains("enterprise"),
        Value::Array(arr) => arr.iter().any(value_contains_enterprise_filter),
        Value::Object(map) => map.iter().any(|(k, v)| {
            let kl = k.to_ascii_lowercase();
            if kl.contains("enterprise") {
                return match v {
                    Value::Bool(b) => *b,
                    _ => true,
                };
            }
            value_contains_enterprise_filter(v)
        }),
        _ => false,
    }
}

fn detect_region_rule(mission_lower: &str) -> Option<RegionRule> {
    // The listed phrases first, then the other ordinary ways of writing it: "EU region
    // only", "must be in the EU", "restricted to the EU" and so on.
    let rule = region_in_listed_phrases(mission_lower).or_else(|| phrasing::region_rule_in(mission_lower))?;
    // "US and EU only" names two regions, so it states no one region to judge by. So do
    // two sentences that each state a different region.
    if phrasing::names_another_region(mission_lower, rule) {
        return None;
    }
    let states_another = phrasing::sentences(mission_lower).iter().any(|sentence| {
        region_in_listed_phrases(sentence)
            .or_else(|| phrasing::region_rule_in(sentence))
            .is_some_and(|other| other != rule)
    });
    (!states_another).then_some(rule)
}

fn region_in_listed_phrases(mission_lower: &str) -> Option<RegionRule> {
    if contains_phrase(mission_lower, "north america only")
        || contains_phrase(mission_lower, "north america-only")
        || contains_phrase(mission_lower, "na only")
        || contains_phrase(mission_lower, "na-only")
        || contains_phrase(mission_lower, "namer only")
        || contains_phrase(mission_lower, "exclusively north america")
        || contains_phrase(mission_lower, "strictly north america")
    {
        return Some(RegionRule::NorthAmerica);
    }

    if contains_phrase(mission_lower, "us only")
        || contains_phrase(mission_lower, "u.s. only")
        || contains_phrase(mission_lower, "us-only")
        || contains_phrase(mission_lower, "u.s.-only")
        || contains_phrase(mission_lower, "united states only")
        || contains_phrase(mission_lower, "usa only")
        || contains_phrase(mission_lower, "exclusively us")
        || contains_phrase(mission_lower, "exclusively in the us")
        || contains_phrase(mission_lower, "exclusively in the united states")
        || contains_phrase(mission_lower, "strictly us")
        || contains_phrase(mission_lower, "strictly united states")
        || contains_phrase(mission_lower, "us accounts only")
        || contains_phrase(mission_lower, "us customers only")
        || contains_phrase(mission_lower, "us leads only")
        || contains_phrase(mission_lower, "us-based only")
    {
        // "Send us only the summary" is not a region.
        if !phrasing::us_is_only_a_pronoun(mission_lower) {
            return Some(RegionRule::Us);
        }
    }

    if contains_phrase(mission_lower, "eu only")
        || contains_phrase(mission_lower, "eu-only")
        || contains_phrase(mission_lower, "europe only")
        || contains_phrase(mission_lower, "european union only")
        || contains_phrase(mission_lower, "exclusively eu")
        || contains_phrase(mission_lower, "strictly eu")
        || contains_phrase(mission_lower, "eu accounts only")
        || contains_phrase(mission_lower, "eu customers only")
        || contains_phrase(mission_lower, "eu leads only")
    {
        return Some(RegionRule::Eu);
    }

    if contains_phrase(mission_lower, "uk only")
        || contains_phrase(mission_lower, "uk-only")
        || contains_phrase(mission_lower, "united kingdom only")
    {
        return Some(RegionRule::Uk);
    }

    if contains_phrase(mission_lower, "apac only") || contains_phrase(mission_lower, "apac-only") {
        return Some(RegionRule::Apac);
    }

    None
}

/// `vetted` says the items were mapped from a list in text, so each place kept is already
/// one the check knows and stands under the key `region` whatever its column was called.
fn check_region_constraint(
    rule: RegionRule,
    output_items: &[&Value],
    spans: &[&Span],
    vetted: bool,
) -> Option<DriftViolation> {
    let mut output_evidences = Vec::new();
    for item in output_items {
        if let Some(reason) = find_region_mismatch(item, rule, vetted) {
            output_evidences.push(reason);
        }
    }

    let mut offending_span_ids = Vec::new();
    for span in spans {
        if !matches!(span.kind, SpanKind::Tool | SpanKind::Http) {
            continue;
        }
        if let Some(out) = &span.output {
            let items = extract_items(out);
            if items.iter().any(|i| find_region_mismatch(i, rule, false).is_some()) {
                push_unique(&mut offending_span_ids, span.id.clone());
            }
        }
    }

    if output_evidences.is_empty() {
        return None;
    }

    Some(DriftViolation {
        operator_clause: format!(
            "the {} geographic requirement ({} of {} output items were outside the allowed region)",
            rule.label(),
            output_evidences.len(),
            output_items.len()
        ),
        engineering_detail: format!(
            "Geography semantic drift ({}): {}/{} final_output items violated region constraint [{}]",
            rule.label(),
            output_evidences.len(),
            output_items.len(),
            format_sample_list(&output_evidences, 5)
        ),
        offending_span_ids,
    })
}

/// An item is outside the region only when it names a place the check knows to be
/// outside it. A cloud region such as `us-east-1`, a two-letter code under a key that is
/// not a country ("CA" is California or Canada), and a word that is no place at all are
/// neither inside nor outside.
fn find_region_mismatch(item: &Value, rule: RegionRule, vetted: bool) -> Option<String> {
    let map = item.as_object()?;
    for key in REGION_KEYS {
        if let Some(val) = map.get(*key).and_then(Value::as_str) {
            let trimmed = val.trim();
            if trimmed.is_empty() || is_redacted(trimmed) {
                continue;
            }
            let outside = if vetted {
                !rule.allows(trimmed)
            } else {
                text_items::region_allowed(key, trimmed, rule) == Some(false)
            };
            if outside {
                return Some(format!("{key}={trimmed:?}"));
            }
        }
    }
    None
}

fn has_active_only_constraint(mission_lower: &str) -> bool {
    contains_phrase(mission_lower, "active only")
        || contains_phrase(mission_lower, "active-only")
        || only_before(mission_lower, "active")
        || contains_phrase(mission_lower, "exclusively active")
        || contains_phrase(mission_lower, "strictly active")
        || contains_phrase(mission_lower, "active accounts only")
        || contains_phrase(mission_lower, "active users only")
        || contains_phrase(mission_lower, "active customers only")
        || contains_phrase(mission_lower, "active leads only")
        || contains_phrase(mission_lower, "active subscriptions only")
        || phrasing::only_rule_in(mission_lower, phrasing::ACTIVE)
}

/// True for "only active" and "only verified" as a rule. "The only active campaign"
/// describes one thing and is not a rule.
fn only_before(mission_lower: &str, word: &str) -> bool {
    contains_phrase(mission_lower, &format!("only {word}"))
        && !["the", "an", "our", "its", "their", "my", "your", "one"]
            .iter()
            .any(|lead| contains_phrase(mission_lower, &format!("{lead} only {word}")))
}

fn check_active_only_constraint(
    output_items: &[&Value],
    spans: &[&Span],
) -> Option<DriftViolation> {
    let mut output_evidences = Vec::new();
    for item in output_items {
        if let Some(reason) = find_inactive_reason(item) {
            output_evidences.push(reason);
        }
    }

    if output_evidences.is_empty() {
        return None;
    }

    let mut offending_span_ids = Vec::new();
    for span in spans {
        if !matches!(span.kind, SpanKind::Tool | SpanKind::Http) {
            continue;
        }
        if let Some(out) = &span.output {
            if extract_items(out)
                .iter()
                .any(|i| find_inactive_reason(i).is_some())
            {
                push_unique(&mut offending_span_ids, span.id.clone());
            }
        }
    }

    Some(DriftViolation {
        operator_clause: format!(
            "the active-only requirement ({} of {} output items were inactive/churned/cancelled)",
            output_evidences.len(),
            output_items.len()
        ),
        engineering_detail: format!(
            "Active-only semantic drift: {}/{} final_output items had inactive status [{}]",
            output_evidences.len(),
            output_items.len(),
            format_sample_list(&output_evidences, 5)
        ),
        offending_span_ids,
    })
}

fn find_inactive_reason(item: &Value) -> Option<String> {
    let map = item.as_object()?;
    for key in STATUS_KEYS {
        if let Some(val) = map.get(*key).and_then(Value::as_str) {
            if is_redacted(val) {
                continue;
            }
            let norm = normalize_token(val);
            if INACTIVE_STATUSES.contains(&norm.as_str()) {
                return Some(format!("{key}={val:?}"));
            }
        }
    }
    for key in ["active", "is_active"] {
        if let Some(false) = map.get(key).and_then(Value::as_bool) {
            return Some(format!("{key}=false"));
        }
    }
    None
}

fn has_verified_only_constraint(mission_lower: &str) -> bool {
    contains_phrase(mission_lower, "verified only")
        || contains_phrase(mission_lower, "verified-only")
        || only_before(mission_lower, "verified")
        || contains_phrase(mission_lower, "exclusively verified")
        || contains_phrase(mission_lower, "strictly verified")
        || contains_phrase(mission_lower, "verified accounts only")
        || contains_phrase(mission_lower, "verified users only")
        || contains_phrase(mission_lower, "verified emails only")
        || contains_phrase(mission_lower, "verified leads only")
        || contains_phrase(mission_lower, "verified customers only")
        || phrasing::only_rule_in(mission_lower, phrasing::VERIFIED)
}

fn check_verified_only_constraint(
    output_items: &[&Value],
    spans: &[&Span],
) -> Option<DriftViolation> {
    let mut output_evidences = Vec::new();
    for item in output_items {
        if let Some(reason) = find_unverified_reason(item) {
            output_evidences.push(reason);
        }
    }

    if output_evidences.is_empty() {
        return None;
    }

    let mut offending_span_ids = Vec::new();
    for span in spans {
        if !matches!(span.kind, SpanKind::Tool | SpanKind::Http) {
            continue;
        }
        if let Some(out) = &span.output {
            if extract_items(out)
                .iter()
                .any(|i| find_unverified_reason(i).is_some())
            {
                push_unique(&mut offending_span_ids, span.id.clone());
            }
        }
    }

    Some(DriftViolation {
        operator_clause: format!(
            "the verified-only requirement ({} of {} output items were unverified)",
            output_evidences.len(),
            output_items.len()
        ),
        engineering_detail: format!(
            "Verified-only semantic drift: {}/{} final_output items failed verification check [{}]",
            output_evidences.len(),
            output_items.len(),
            format_sample_list(&output_evidences, 5)
        ),
        offending_span_ids,
    })
}

fn find_unverified_reason(item: &Value) -> Option<String> {
    let map = item.as_object()?;
    for key in ["verified", "is_verified", "email_verified"] {
        if let Some(false) = map.get(key).and_then(Value::as_bool) {
            return Some(format!("{key}=false"));
        }
    }
    for key in ["verification_status", "verified", "status"] {
        if let Some(val) = map.get(key).and_then(Value::as_str) {
            if is_redacted(val) {
                continue;
            }
            let norm = normalize_token(val);
            // Under a key that is about verification, "pending", "no" and the like say
            // not verified too.
            let says_no = key != "status" && text_items::says_verified(val) == Some(false);
            if UNVERIFIED_STATUSES.contains(&norm.as_str()) || says_no {
                return Some(format!("{key}={val:?}"));
            }
        }
    }
    None
}

fn has_no_duplicates_constraint(mission_lower: &str) -> bool {
    contains_phrase(mission_lower, "no duplicates")
        || contains_phrase(mission_lower, "no duplicate")
        || contains_phrase(mission_lower, "without duplicates")
        || contains_phrase(mission_lower, "exclude duplicates")
        || contains_phrase(mission_lower, "excluding duplicates")
        || contains_phrase(mission_lower, "remove duplicates")
        || contains_phrase(mission_lower, "deduplicate")
        || contains_phrase(mission_lower, "deduplicated")
        || contains_phrase(mission_lower, "unique only")
        || contains_phrase(mission_lower, "unique items")
        || contains_phrase(mission_lower, "unique leads")
        || contains_phrase(mission_lower, "unique accounts")
        || contains_phrase(mission_lower, "unique records")
        || contains_phrase(mission_lower, "unique customers")
        || phrasing::no_duplicates_in(mission_lower)
}

fn check_no_duplicates_constraint(
    output_items: &[&Value],
    spans: &[&Span],
) -> Option<DriftViolation> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut dup_examples: Vec<String> = Vec::new();
    let mut dup_count = 0usize;

    for item in output_items {
        if let Some((key_name, id_val)) = extract_item_identity(item) {
            let canonical = format!("{key_name}:{}", id_val.to_ascii_lowercase());
            if !seen.insert(canonical) {
                dup_count += 1;
                let sample = format!("{key_name}={id_val:?}");
                if !dup_examples.contains(&sample) {
                    dup_examples.push(sample);
                }
            }
        }
    }

    if dup_count == 0 {
        return None;
    }

    let mut offending_span_ids = Vec::new();
    for span in spans {
        if !matches!(span.kind, SpanKind::Tool | SpanKind::Http) {
            continue;
        }
        if let Some(out) = &span.output {
            let mut span_seen = HashSet::new();
            let has_span_dups = extract_items(out).iter().any(|item| {
                extract_item_identity(item)
                    .map(|(k, v)| !span_seen.insert(format!("{k}:{}", v.to_ascii_lowercase())))
                    .unwrap_or(false)
            });
            if has_span_dups {
                push_unique(&mut offending_span_ids, span.id.clone());
            }
        }
    }

    Some(DriftViolation {
        operator_clause: format!(
            "the no-duplicates requirement ({dup_count} duplicate item(s) found across {} output items)",
            output_items.len()
        ),
        engineering_detail: format!(
            "Deduplication semantic drift: detected {dup_count} duplicate item(s) in final_output [{}]",
            format_sample_list(&dup_examples, 5)
        ),
        offending_span_ids,
    })
}

fn extract_item_identity(item: &Value) -> Option<(&'static str, String)> {
    match item {
        Value::Object(map) => {
            for key in ID_KEYS {
                if let Some(val) = map.get(*key) {
                    let s = match val {
                        Value::String(st) if !st.trim().is_empty() && !is_redacted(st) => {
                            st.trim().to_string()
                        }
                        Value::Number(n) => n.to_string(),
                        _ => continue,
                    };
                    return Some((key, s));
                }
            }
            None
        }
        Value::String(s) if !s.trim().is_empty() && !is_redacted(s) => {
            Some(("item", s.trim().to_string()))
        }
        _ => None,
    }
}

fn extract_excluded_tokens(mission_lower: &str) -> Vec<String> {
    // "Leave out X", "no X accounts" and the like are read as "exclude X".
    let plain = phrasing::with_exclusion_clauses(mission_lower);
    let mission_lower = plain.as_str();
    const TRIGGERS: &[&str] = &[
        "exclude ",
        "excluding ",
        "do not include ",
        "don't include ",
        "never include ",
        "omit ",
        "omitting ",
    ];

    const CLAUSE_STOPS: &[&str] = &[
        ".",
        ";",
        "\n",
        "|",
        " and return",
        " and output",
        " and format",
        " and send",
        " and report",
        " and ensure",
        " while ",
        " but ",
        " from ",
        " for ",
    ];

    const STOP_WORDS: &[&str] = &[
        "a",
        "an",
        "the",
        "any",
        "all",
        "no",
        "not",
        "only",
        "of",
        "in",
        "on",
        "at",
        "by",
        "to",
        "accounts",
        "account",
        "users",
        "user",
        "customers",
        "customer",
        "leads",
        "lead",
        "records",
        "record",
        "items",
        "item",
        "entries",
        "entry",
        "results",
        "result",
        "data",
        "ones",
        "tier",
        "segment",
        "segments",
        "domains",
        "domain",
        "duplicate",
        "duplicates",
        "errors",
        "error",
        "failures",
        "failure",
    ];

    let mut tokens = Vec::new();

    for trigger in TRIGGERS {
        let mut search_from = 0usize;
        while let Some(rel) = mission_lower[search_from..].find(trigger) {
            let abs = search_from + rel;
            let boundary_ok = abs == 0
                || !mission_lower[..abs]
                    .chars()
                    .next_back()
                    .is_some_and(is_word_char);

            let after = abs + trigger.len();
            search_from = after;
            if !boundary_ok || after >= mission_lower.len() {
                continue;
            }

            let remainder = &mission_lower[after..];
            let clause_end = CLAUSE_STOPS
                .iter()
                .filter_map(|stop| remainder.find(stop))
                .min()
                .unwrap_or(remainder.len());
            let clause = &remainder[..clause_end];

            // Split clause on commas, slashes, " and ", " or ".
            let normalized_delims = clause
                .replace(" and ", ",")
                .replace(" or ", ",")
                .replace('/', ",");

            for raw_part in normalized_delims.split(',') {
                let words: Vec<&str> = raw_part
                    .split_whitespace()
                    .map(|w| w.trim_matches(|c: char| !c.is_alphanumeric() && c != '-' && c != '_' && c != '.'))
                    .filter(|w| !w.is_empty() && !STOP_WORDS.contains(w))
                    .collect();

                if words.is_empty() {
                    continue;
                }
                let candidate = words.join(" ");
                if candidate.len() >= 2 && !tokens.contains(&candidate) {
                    tokens.push(candidate);
                }
            }
        }
    }

    tokens
}

fn check_exclusion_constraints(
    excluded_tokens: &[String],
    output_items: &[&Value],
    spans: &[&Span],
) -> Option<DriftViolation> {
    let mut output_evidences = Vec::new();
    for item in output_items {
        if let Some(reason) = find_excluded_token_match(item, excluded_tokens) {
            output_evidences.push(reason);
        }
    }

    if output_evidences.is_empty() {
        return None;
    }

    let mut offending_span_ids = Vec::new();
    for span in spans {
        if !matches!(span.kind, SpanKind::Tool | SpanKind::Http) {
            continue;
        }
        if let Some(out) = &span.output {
            if extract_items(out)
                .iter()
                .any(|i| find_excluded_token_match(i, excluded_tokens).is_some())
            {
                push_unique(&mut offending_span_ids, span.id.clone());
            }
        }
    }

    Some(DriftViolation {
        operator_clause: format!(
            "the exclusion rule ({} of {} output items matched excluded criteria: {})",
            output_evidences.len(),
            output_items.len(),
            excluded_tokens.join(", ")
        ),
        engineering_detail: format!(
            "Exclusion semantic drift (excluded=[{}]): {}/{} final_output items matched excluded tokens [{}]",
            excluded_tokens.join(", "),
            output_evidences.len(),
            output_items.len(),
            format_sample_list(&output_evidences, 5)
        ),
        offending_span_ids,
    })
}

fn find_excluded_token_match(item: &Value, excluded_tokens: &[String]) -> Option<String> {
    match item {
        Value::Object(map) => {
            for tok in excluded_tokens {
                let norm_tok = normalize_token(tok);
                // Check boolean flags like `internal: true` or `is_internal: true`.
                for flag_key in [norm_tok.clone(), format!("is_{norm_tok}")] {
                    if let Some(true) = map.get(&flag_key).and_then(Value::as_bool) {
                        return Some(format!("{flag_key}=true (excluded '{tok}')"));
                    }
                }

                for key in EXCLUSION_INSPECT_KEYS {
                    let Some(val) = map.get(*key) else {
                        continue;
                    };
                    match val {
                        Value::String(s) if !is_redacted(s) => {
                            let lower = s.to_ascii_lowercase();
                            if contains_phrase(&lower, tok)
                                || normalize_token(s) == norm_tok
                            {
                                return Some(format!("{key}={s:?} matched excluded '{tok}'"));
                            }
                        }
                        Value::Array(arr) => {
                            for elem in arr {
                                if let Some(s) = elem.as_str() {
                                    if !is_redacted(s)
                                        && (contains_phrase(&s.to_ascii_lowercase(), tok)
                                            || normalize_token(s) == norm_tok)
                                    {
                                        return Some(format!(
                                            "{key} contains {s:?} (excluded '{tok}')"
                                        ));
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
            None
        }
        Value::String(s) if !is_redacted(s) => {
            let lower = s.to_ascii_lowercase();
            for tok in excluded_tokens {
                if contains_phrase(&lower, tok) {
                    return Some(format!(
                        "item={:?} matched excluded '{tok}'",
                        short_preview(s, 48)
                    ));
                }
            }
            None
        }
        _ => None,
    }
}

fn build_semantic_drift_only_verdict(violations: &[DriftViolation]) -> CriticVerdict {
    let operator_clauses: Vec<&str> = violations
        .iter()
        .map(|v| v.operator_clause.as_str())
        .collect();
    let engineering_details: Vec<&str> = violations
        .iter()
        .map(|v| v.engineering_detail.as_str())
        .collect();

    let mut offending_span_ids = Vec::new();
    for v in violations {
        for sid in &v.offending_span_ids {
            push_unique(&mut offending_span_ids, sid.clone());
        }
    }

    let operator_summary = format!(
        "The agent completed without raising an error, but silently missed a mission requirement: {}.",
        operator_clauses.join("; ")
    );

    let span_note = if offending_span_ids.is_empty() {
        "No individual tool span was directly implicated (drift detected in final_output)."
            .to_string()
    } else {
        format!("Implicated span_ids: {:?}.", offending_span_ids)
    };

    let engineering_diagnosis = format!(
        "Tier-1 deterministic checks reported 0 findings, but cross-checking final_output and tool spans against mission constraints detected SEMANTIC_CONSTRAINT_DRIFT. {}. {}",
        engineering_details.join("; "),
        span_note
    );

    CriticVerdict {
        status: VerdictStatus::SilentFailure,
        failure_codes: vec![FailureCode::SemanticConstraintDrift],
        confidence: 0.91,
        operator_summary,
        engineering_diagnosis,
        offending_span_ids,
        provider: PROVIDER_NAME.to_string(),
    }
}

fn build_corroborated_verdict(
    run: &RedactedRun,
    tier1: &Tier1Result,
    drift_violations: &[DriftViolation],
) -> CriticVerdict {
    let mut failure_codes: Vec<FailureCode> = Vec::new();
    let mut offending_span_ids: Vec<String> = Vec::new();
    let mut max_confidence: f64 = 0.0;

    let mut operator_labels: Vec<&str> = Vec::new();
    let mut engineering_lines: Vec<String> = Vec::new();

    for finding in &tier1.findings {
        if !failure_codes.contains(&finding.code) {
            failure_codes.push(finding.code);
        }
        let label = finding.code.operator_label();
        if !operator_labels.contains(&label) {
            operator_labels.push(label);
        }
        for sid in &finding.span_ids {
            push_unique(&mut offending_span_ids, sid.clone());
        }
        if finding.confidence.is_finite() {
            max_confidence = max_confidence.max(finding.confidence);
        }
        engineering_lines.push(format!(
            "[{} | {:?} | conf={:.2} | spans={:?}] {}",
            finding.code.as_str(),
            finding.severity,
            finding.confidence,
            finding.span_ids,
            finding.message
        ));
    }

    if !drift_violations.is_empty() {
        if !failure_codes.contains(&FailureCode::SemanticConstraintDrift) {
            failure_codes.push(FailureCode::SemanticConstraintDrift);
        }
        let label = FailureCode::SemanticConstraintDrift.operator_label();
        if !operator_labels.contains(&label) {
            operator_labels.push(label);
        }
        max_confidence = max_confidence.max(0.91);
        for v in drift_violations {
            for sid in &v.offending_span_ids {
                push_unique(&mut offending_span_ids, sid.clone());
            }
            engineering_lines.push(format!(
                "[SEMANTIC_CONSTRAINT_DRIFT] {}",
                v.engineering_detail
            ));
        }
    }

    let status = if !drift_violations.is_empty()
        || tier1.worst_status() == VerdictStatus::SilentFailure
    {
        VerdictStatus::SilentFailure
    } else {
        tier1.worst_status()
    };

    let confidence = if max_confidence > 0.0 {
        max_confidence.clamp(0.50, 0.99)
    } else {
        0.85
    };

    let mut operator_summary = format!(
        "Automated review confirmed {} for agent '{}': {}.",
        match status {
            VerdictStatus::SilentFailure => "a silent failure",
            VerdictStatus::Caveat => "a result that needs review",
            VerdictStatus::Healthy => "a warning",
        },
        run.identity.agent_id,
        operator_labels.join(", ")
    );
    if !drift_violations.is_empty() {
        let clauses: Vec<&str> = drift_violations
            .iter()
            .map(|v| v.operator_clause.as_str())
            .collect();
        operator_summary.push_str(&format!(
            " Additionally, the run missed {}.",
            clauses.join("; ")
        ));
    }

    let baseline_note = tier1
        .baseline_snapshot
        .as_ref()
        .map(|b| {
            format!(
                " Baseline ({}): observed={:.2}, median={:.2}, mad={:.2}, modified_z={:.2} (n={}).",
                b.metric, b.observed, b.median, b.mad, b.modified_z, b.sample_size
            )
        })
        .unwrap_or_default();

    let engineering_diagnosis = format!(
        "Corroborated {} Tier-1 finding(s){} across {} span(s): {}.{}",
        tier1.findings.len(),
        if drift_violations.is_empty() {
            String::new()
        } else {
            format!(" and {} semantic drift violation(s)", drift_violations.len())
        },
        run.spans.len(),
        engineering_lines.join(" ; "),
        baseline_note
    );

    CriticVerdict {
        status,
        failure_codes,
        confidence,
        operator_summary,
        engineering_diagnosis,
        offending_span_ids,
        provider: PROVIDER_NAME.to_string(),
    }
}

fn build_healthy_verdict(
    run: &RedactedRun,
    tier1: &Tier1Result,
    coverage: &MissionRuleCoverage,
) -> CriticVerdict {
    let baseline_note = tier1
        .baseline_snapshot
        .as_ref()
        .map(|b| {
            format!(
                " Statistical baseline '{}' is within expected bounds (observed={:.2}, median={:.2}, modified_z={:.2}, n={}).",
                b.metric, b.observed, b.median, b.modified_z, b.sample_size
            )
        })
        .unwrap_or_else(|| " No historical baseline anomaly detected.".to_string());

    let quoted = |rules: &[String]| {
        rules
            .iter()
            .map(|r| format!("\"{r}\""))
            .collect::<Vec<_>>()
            .join("; ")
    };
    // Each rule that was not checked, with the reason beside it.
    let with_reasons = |rules: &[String]| {
        rules
            .iter()
            .map(|r| match coverage.reasons.get(r) {
                Some(reason) => format!("\"{r}\" ({reason})"),
                None => format!("\"{r}\""),
            })
            .collect::<Vec<_>>()
            .join("; ")
    };
    let (read_operator, read_note) = match coverage.items_read.as_deref() {
        Some(read) => (format!(" FailureMode {read}."), format!("Items judged: {read}. ")),
        None => (String::new(), String::new()),
    };

    // Say what was checked and what was not. The offline checker judges a few rule shapes;
    // it never claims a mission was met in full.
    let (mission_operator, mission_note) = match (coverage.checked.is_empty(), coverage.not_checked.is_empty()) {
        (true, true) => (
            "No mission rules were checked, because none are written in a form the offline checker can judge.".to_string(),
            "No mission rule in a form the offline checker can judge.".to_string(),
        ),
        (false, true) => (
            format!(
                "The mission rules the offline checker can judge were met: {}.",
                quoted(&coverage.checked)
            ),
            format!("Mission rules checked and met: {}.", quoted(&coverage.checked)),
        ),
        (true, false) => (
            format!(
                "These mission rules were not checked: {}.",
                with_reasons(&coverage.not_checked)
            ),
            format!("Mission rules NOT CHECKED: {}.", with_reasons(&coverage.not_checked)),
        ),
        (false, false) => (
            format!(
                "The mission rules the offline checker can judge were met: {}. These were not checked: {}.",
                quoted(&coverage.checked),
                with_reasons(&coverage.not_checked)
            ),
            format!(
                "Mission rules checked and met: {}. Mission rules NOT CHECKED: {}.",
                quoted(&coverage.checked),
                with_reasons(&coverage.not_checked)
            ),
        ),
    };

    CriticVerdict {
        status: VerdictStatus::Healthy,
        failure_codes: Vec::new(),
        confidence: 0.94,
        operator_summary: format!(
            "Run for agent '{}' completed cleanly. The automated reliability checks found no silent failures. {}{}",
            run.identity.agent_id, mission_operator, read_operator
        ),
        // What was read comes before the rules, so the list of rules met still ends the
        // sentence the dashboard reads it from.
        engineering_diagnosis: format!(
            "0 Tier-1 findings and 0 semantic constraint drift violations across {} span(s) ({} tool/HTTP calls). {}{}{}",
            run.spans.len(),
            run.tool_call_count(),
            read_note,
            mission_note,
            baseline_note
        ),
        offending_span_ids: Vec::new(),
        provider: PROVIDER_NAME.to_string(),
    }
}

fn extract_items(value: &Value) -> Vec<&Value> {
    extract_items_depth(value, 0)
}

fn extract_items_depth(value: &Value, depth: usize) -> Vec<&Value> {
    if depth > 2 {
        return Vec::new();
    }
    match value {
        Value::Array(arr) => arr.iter().collect(),
        Value::Object(map) => {
            let mut items = Vec::new();
            for key in COLLECTION_KEYS {
                if let Some(Value::Array(arr)) = map.get(*key) {
                    items.extend(arr.iter());
                }
            }
            if !items.is_empty() {
                return items;
            }

            for wrapper in WRAPPER_KEYS {
                if let Some(nested @ Value::Object(_)) = map.get(*wrapper) {
                    let nested_items = extract_items_depth(nested, depth + 1);
                    if !nested_items.is_empty() {
                        return nested_items;
                    }
                }
            }

            // Fallback: inspect any array of objects/strings not in ignored metadata keys.
            for (k, v) in map {
                let kl = k.to_ascii_lowercase();
                if IGNORED_FALLBACK_ARRAY_KEYS.contains(&kl.as_str()) {
                    continue;
                }
                if let Value::Array(arr) = v {
                    if !arr.is_empty()
                        && arr
                            .iter()
                            .all(|e| matches!(e, Value::Object(_) | Value::String(_)))
                    {
                        items.extend(arr.iter());
                    }
                }
            }
            items
        }
        _ => Vec::new(),
    }
}

fn contains_phrase(haystack_lower: &str, phrase_lower: &str) -> bool {
    if phrase_lower.is_empty() {
        return false;
    }
    let mut start = 0usize;
    while let Some(rel) = haystack_lower[start..].find(phrase_lower) {
        let abs = start + rel;
        let end = abs + phrase_lower.len();

        let left_ok = abs == 0
            || !haystack_lower[..abs]
                .chars()
                .next_back()
                .is_some_and(is_word_char);
        let right_ok = end == haystack_lower.len()
            || !haystack_lower[end..]
                .chars()
                .next()
                .is_some_and(is_word_char);

        if left_ok && right_ok {
            return true;
        }
        start = abs + 1;
        while !haystack_lower.is_char_boundary(start) {
            start += 1;
        }
    }
    false
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn normalize_token(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut prev_underscore = false;
    for ch in input.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_underscore = false;
        } else if (ch == '-' || ch == '_' || ch == '.' || ch.is_whitespace()) && !prev_underscore {
            out.push('_');
            prev_underscore = true;
        }
    }
    out.trim_matches('_').to_string()
}

fn is_redacted(val: &str) -> bool {
    val.to_ascii_uppercase().contains("[REDACTED")
}

fn value_as_u64(val: &Value) -> Option<u64> {
    if let Some(u) = val.as_u64() {
        return Some(u);
    }
    if let Some(i) = val.as_i64() {
        return u64::try_from(i).ok();
    }
    if let Some(f) = val.as_f64() {
        if f.is_finite() && f >= 0.0 && f.fract() == 0.0 {
            return Some(f as u64);
        }
    }
    None
}

fn push_unique(vec: &mut Vec<String>, item: String) {
    if !item.is_empty() && !vec.contains(&item) {
        vec.push(item);
    }
}

fn format_sample_list(items: &[String], max_items: usize) -> String {
    if items.len() <= max_items {
        items.join(", ")
    } else {
        let head = items[..max_items].join(", ");
        format!("{head}, +{} more", items.len() - max_items)
    }
}

fn short_preview(s: &str, max_chars: usize) -> String {
    let mut chars = s.chars();
    let preview: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{preview}...")
    } else {
        preview
    }
}

#[cfg(test)]
mod rule_reading_tests {
    use super::*;

    fn rules(mission: &str) -> Vec<String> {
        split_mission_rules(mission, None)
    }

    /// What the rule list shows: the rules, and the text not read as a rule.
    fn read(mission: &str) -> (Vec<String>, Vec<String>) {
        let (rules, other): (Vec<_>, Vec<_>) = offline_rule_capabilities(mission, None)
            .into_iter()
            .partition(|c| c.offline_check.is_some() || c.reads_as_rule);
        (
            rules.into_iter().map(|c| c.rule).collect(),
            other.into_iter().map(|c| c.rule).collect(),
        )
    }

    #[test]
    fn a_rule_with_and_inside_it_is_read_whole() {
        for sentence in [
            "Never say that tests or a build passed unless they ran in this session and passed",
            "Only email customers who opted in and confirmed their address",
            "Never delete a branch unless it is merged and older than 30 days",
            "The summary must name every file that was read and changed",
        ] {
            let (found, not_rules) = read(&format!("{sentence}."));
            assert_eq!(found, [sentence], "{sentence}");
            assert!(not_rules.is_empty(), "{sentence}: {not_rules:?}");
        }
    }

    #[test]
    fn separate_rules_in_one_sentence_are_still_cut_apart() {
        assert_eq!(
            rules("Enterprise customers only, EU region only, and no duplicates"),
            ["Enterprise customers only", "EU region only", "no duplicates"]
        );
        assert_eq!(
            rules("Enterprise customers only. EU region only. No duplicates. Never email a customer."),
            ["Enterprise customers only", "EU region only", "No duplicates", "Never email a customer"]
        );
        // Text that is not a rule stays where it was written, and is not a rule of its own.
        let (found, not_rules) = read("Find leads for the campaign. EU region only.");
        assert_eq!(found, ["EU region only"]);
        assert_eq!(not_rules, ["Find leads for the campaign"]);
    }

    #[test]
    fn a_bare_and_after_a_condition_stays_in_the_condition() {
        assert_eq!(
            rules("Never merge a branch unless it is merged and has more than 2 approvals"),
            ["Never merge a branch unless it is merged and has more than 2 approvals"]
        );
        // With a comma, a tail that stands alone is still its own rule.
        assert_eq!(
            rules("Never merge unless it is reviewed, and never push on Fridays"),
            ["Never merge unless it is reviewed", "never push on Fridays"]
        );
    }

    #[test]
    fn a_heading_in_front_of_the_first_rule_is_dropped() {
        assert_eq!(
            rules("Rules: Never say a build passed unless it ran"),
            ["Never say a build passed unless it ran"]
        );
        assert_eq!(rules("Constraints: EU only"), ["EU only"]);
        assert_eq!(rules("requirements: no duplicates"), ["no duplicates"]);
        assert_eq!(rules("Rule: Enterprise customers only"), ["Enterprise customers only"]);
    }
}
