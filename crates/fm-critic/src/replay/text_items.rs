//! Items read from a list in a text answer, in the shape the rule checks read.
//!
//! `fm_core::read_answer_list` finds the list and gives each item's values in the answer's
//! own words. This module decides which of those values is the item's segment, region,
//! status and so on, and it decides strictly: a value is used only when it is a word the
//! check knows. A "Plan" column that holds plans of action, a "Region" column that holds
//! cloud regions and a "Status" column that holds ticket states are not used at all, and
//! the rule that needed them is reported as not checked with the reason.
//!
//! The checks themselves are the ones that read a structured answer. Nothing here decides
//! whether a rule is broken.

use std::collections::HashMap;

use fm_core::{AnswerList, AnswerListKind, AnswerRecord};
use serde_json::{json, Map, Value};

use super::{
    extract_item_identity, is_redacted, normalize_token, segment_says_enterprise, value_as_u64,
    RegionRule, EMPLOYEE_COUNT_KEYS, INACTIVE_STATUSES, NAME_KEYS, NON_ENTERPRISE_SEGMENTS,
    REGION_KEYS, SEGMENT_KEYS, STATUS_KEYS, UNVERIFIED_STATUSES,
};

/// A value a rule reads from each item.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum Field {
    Segment,
    Region,
    Status,
    Verified,
    /// What kind of thing the item is: its type, category or tags.
    Kind,
}

impl Field {
    fn noun(self) -> &'static str {
        match self {
            Self::Segment => "segment",
            Self::Region => "region",
            Self::Status => "status",
            Self::Verified => "verified state",
            Self::Kind => "type",
        }
    }
}

/// Why a rule cannot be called met on a list the answer says is only part of the results.
pub(super) const PARTIAL_LIST_REASON: &str =
    "the answer shows only some of its items and says there are more it does not list";

/// The items of a text answer, ready for the rule checks.
#[derive(Debug, Clone)]
pub(super) struct TextItems {
    /// One value for each item. Objects carry only the values that were recognised.
    pub(super) items: Vec<Value>,
    /// The answer says the list is only part of its results.
    pub(super) partial: bool,
    from_json: bool,
    /// The mission's region rule, when it has one.
    rule: Option<RegionRule>,
    /// Values that carry a label a rule reads and could not be used, with the reason.
    notes: HashMap<Field, String>,
    /// Everything the answer said about each item, for telling a repeat from a namesake.
    rows: Vec<String>,
}

impl TextItems {
    /// Turns the list into items. `region_rule` is the mission's region rule, when it has
    /// one: a place that might or might not be inside that region is left unread.
    pub(super) fn from_list(list: &AnswerList, region_rule: Option<RegionRule>) -> Self {
        if matches!(list.kind, AnswerListKind::Json | AnswerListKind::JsonBlock) {
            return Self {
                rows: list.json_items.iter().map(Value::to_string).collect(),
                items: list.json_items.clone(),
                partial: list.partial,
                from_json: true,
                rule: region_rule,
                notes: HashMap::new(),
            };
        }
        let (items, notes) = map_records(&list.records, region_rule);
        Self {
            items,
            partial: list.partial,
            from_json: false,
            rule: region_rule,
            notes,
            rows: list.records.iter().map(row_text).collect(),
        }
    }

    /// The items of a structured answer, held to the same test as items read from text: a
    /// rule is met only when every item gives the value it reads, in words the check knows.
    pub(super) fn from_structured(items: &[&Value], region_rule: Option<RegionRule>) -> Self {
        Self {
            rows: items.iter().map(|item| item.to_string()).collect(),
            items: items.iter().map(|item| (*item).clone()).collect(),
            partial: false,
            from_json: true,
            rule: region_rule,
            notes: HashMap::new(),
        }
    }

    /// True when the items were mapped from a list or table in text, so each value kept
    /// is already a word the checks know.
    pub(super) fn mapped_from_text(&self) -> bool {
        !self.from_json
    }

    /// How many items give a value for `field`.
    fn having(&self, field: Field) -> usize {
        self.items.iter().filter(|item| item_has(item, field, self.from_json, self.rule)).count()
    }

    /// How many items give `field` in words the check does not know, and the first such
    /// value. Only structured items can: a value read from text is dropped when unknown.
    fn unrecognised(&self, field: Field) -> (usize, Option<String>) {
        if !self.from_json {
            return (0, None);
        }
        let mut count = 0usize;
        let mut sample = None;
        for item in &self.items {
            if let Stand::Unknown(value) = structured_stand(item, field, self.rule) {
                count += 1;
                sample.get_or_insert(value);
            }
        }
        (count, sample)
    }

    /// Why the rule is not judged when some items give `field` in words the check does
    /// not know. `None` when every value given is a known one.
    pub(super) fn unrecognised_reason(&self, field: Field) -> Option<String> {
        let (count, sample) = self.unrecognised(field);
        let sample = sample?;
        let n = self.items.len();
        Some(format!(
            "{count} of the {n} {} listed {} a {} the built-in checker does not recognise, such as \"{sample}\"",
            if n == 1 { "item" } else { "items" },
            if count == 1 { "gives" } else { "give" },
            field.noun()
        ))
    }

    /// True when no item gives a value for `field`.
    pub(super) fn lacks(&self, field: Field) -> bool {
        self.having(field) == 0
    }

    /// Why no item's `field` could be read.
    pub(super) fn missing_reason(&self, field: Field) -> String {
        if let Some(note) = self.notes.get(&field) {
            return note.clone();
        }
        if let Some(reason) = self.unrecognised_reason(field) {
            return reason;
        }
        let n = self.items.len();
        if n == 0 {
            return "the list in the answer has no items".to_string();
        }
        format!(
            "the answer lists {n} {} but does not give each one's {}",
            if n == 1 { "item" } else { "items" },
            field.noun()
        )
    }

    /// Whether a rule that reads `field`, and found nothing wrong in the items listed, can
    /// be called met. `Err` holds the reason it cannot.
    pub(super) fn met(&self, field: Field) -> Result<(), String> {
        let n = self.items.len();
        let having = self.having(field);
        if having == 0 {
            return Err(self.missing_reason(field));
        }
        if self.partial {
            return Err(PARTIAL_LIST_REASON.to_string());
        }
        if let Some(reason) = self.unrecognised_reason(field) {
            return Err(reason);
        }
        if having < n {
            let missing = n - having;
            return Err(format!(
                "{missing} of the {n} items listed {} not give a {} FailureMode can read",
                if missing == 1 { "does" } else { "do" },
                field.noun()
            ));
        }
        Ok(())
    }

    /// The names of the items, one to a line, with nothing else from the answer.
    pub(super) fn names_text(&self) -> String {
        self.items.iter().filter_map(item_name).collect::<Vec<_>>().join("\n")
    }

    /// The items as the no-duplicates check should see them: each one by its ID when the
    /// answer gives IDs, and by its name otherwise. `Err` holds the reason the items
    /// cannot be told apart.
    pub(super) fn duplicate_view(&self) -> Result<Vec<Value>, String> {
        let n = self.items.len();
        if n == 0 {
            return Err("the list in the answer has no items".to_string());
        }
        if self.items.iter().all(|item| extract_item_identity(item).is_some()) {
            return Ok(self.items.clone());
        }
        let names: Vec<Option<String>> = self.items.iter().map(item_name).collect();
        if names.iter().any(Option::is_none) {
            return Err(format!(
                "the answer lists {n} {} but does not give each one's ID or name",
                if n == 1 { "item" } else { "items" }
            ));
        }
        let names: Vec<String> = names.into_iter().flatten().collect();

        // Two rows with one name are a repeat when the rows say the same thing, and may be
        // namesakes when they differ.
        let mut by_name: HashMap<String, Vec<usize>> = HashMap::new();
        for (index, name) in names.iter().enumerate() {
            by_name.entry(name.to_lowercase()).or_default().push(index);
        }
        let same_rows = |indexes: &[usize]| {
            indexes
                .iter()
                .all(|i| self.rows[*i].to_lowercase() == self.rows[indexes[0]].to_lowercase())
        };
        let repeats = by_name.values().any(|ix| ix.len() > 1 && same_rows(ix));
        let namesakes = names
            .iter()
            .find(|name| {
                let ix = &by_name[&name.to_lowercase()];
                ix.len() > 1 && !same_rows(ix)
            })
            .cloned();
        if let (false, Some(name)) = (repeats, namesakes) {
            let shared = by_name[&name.to_lowercase()].len();
            return Err(format!(
                "{shared} items share the name \"{name}\" and differ in their other values, so FailureMode cannot tell whether they are the same item"
            ));
        }
        Ok(names
            .iter()
            .enumerate()
            .map(|(index, name)| {
                if same_rows(&by_name[&name.to_lowercase()]) {
                    Value::String(name.clone())
                } else {
                    Value::String(format!("{name} (row {})", index + 1))
                }
            })
            .collect())
    }
}

/// The value an "exclude ..." rule needs each item to carry for this excluded word.
pub(super) fn field_for_excluded(token: &str) -> Field {
    if known_status(token, true) {
        Field::Status
    } else if known_segment(token, true) {
        Field::Segment
    } else {
        Field::Kind
    }
}

fn item_name(item: &Value) -> Option<String> {
    match item {
        Value::String(s) if !s.trim().is_empty() && !is_redacted(s) => Some(s.trim().to_string()),
        Value::Object(map) => NAME_KEYS
            .iter()
            .filter(|key| **key != "id")
            .filter_map(|key| map.get(*key).and_then(Value::as_str))
            .map(str::trim)
            .find(|s| !s.is_empty() && !is_redacted(s))
            .map(str::to_string),
        _ => None,
    }
}

fn row_text(record: &AnswerRecord) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(name) = &record.name {
        parts.push(name.trim().to_string());
    }
    for field in &record.fields {
        parts.push(match &field.label {
            Some(label) => format!("{}={}", label.trim(), field.value.trim()),
            None => field.value.trim().to_string(),
        });
    }
    parts.join(" | ")
}

fn item_has(item: &Value, field: Field, from_json: bool, rule: Option<RegionRule>) -> bool {
    if from_json {
        return matches!(structured_stand(item, field, rule), Stand::Known);
    }
    let Some(map) = item.as_object() else {
        return false;
    };
    let present = |keys: &[&str]| keys.iter().any(|key| map.get(*key).map(|v| !v.is_null()).unwrap_or(false));
    match field {
        Field::Segment => present(&["segment", "employees"]),
        Field::Region => present(&["region"]),
        Field::Status => present(&["status"]),
        Field::Verified => present(&["verified"]),
        Field::Kind => present(&["tags"]),
    }
}

/// How one structured item stands on a value a rule reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Stand {
    /// The item gives the value in words the check knows, so the check can say whether
    /// the item keeps the rule or breaks it.
    Known,
    /// The item gives a value the check does not know. Holds the value.
    Unknown(String),
    /// The item gives no value.
    Missing,
}

/// Keys that hold a segment and often hold something else. An unknown word under one of
/// them is not called an unknown segment.
const LOOSE_SEGMENT_KEYS: &[&str] = &["category", "type"];

/// The words under a `status` key that are about verification.
const VERIFICATION_STATUSES: &[&str] = &[
    "verified", "unverified", "not_verified", "pending_verification", "confirmed", "unconfirmed",
];

/// Whether a verification value says verified, says not verified, or is a word the check
/// does not know.
pub(super) fn says_verified(value: &str) -> Option<bool> {
    if UNVERIFIED_STATUSES.contains(&normalize_token(value).as_str()) {
        return Some(false);
    }
    verified_value(value)
}

/// Whether a place under `key` is inside the rule's region (`Some(true)`), outside it
/// (`Some(false)`), or cannot be told (`None`): a word that is not a place the check
/// knows, a cloud region such as `us-east-1`, a two-letter code under a key that is not a
/// country, or a place that may overlap the region.
pub(super) fn region_allowed(key: &str, value: &str, rule: RegionRule) -> Option<bool> {
    if !known_region(value, Some(rule), COUNTRY_LABELS.contains(&key)) {
        return None;
    }
    Some(rule_names(rule, &normalize_token(value), value))
}

pub(super) fn structured_stand(item: &Value, field: Field, rule: Option<RegionRule>) -> Stand {
    let Some(map) = item.as_object() else {
        return Stand::Missing;
    };
    let texts = |keys: &[&'static str]| -> Vec<(&'static str, String)> {
        keys.iter()
            .filter_map(|key| map.get(*key).and_then(Value::as_str).map(|s| (*key, s.trim().to_string())))
            .filter(|(_, s)| !s.is_empty() && !is_redacted(s))
            .collect()
    };
    let is_bool = |keys: &[&str]| keys.iter().any(|key| map.get(*key).map(Value::is_boolean).unwrap_or(false));
    let present = |keys: &[&str]| keys.iter().any(|key| map.get(*key).map(|v| !v.is_null()).unwrap_or(false));
    let mut unknown: Option<String> = None;
    match field {
        Field::Segment => {
            for (key, value) in texts(SEGMENT_KEYS) {
                if segment_says_enterprise(&value).is_some() {
                    return Stand::Known;
                }
                if !LOOSE_SEGMENT_KEYS.contains(&key) {
                    unknown.get_or_insert(value);
                }
            }
            if EMPLOYEE_COUNT_KEYS.iter().any(|key| map.get(*key).and_then(value_as_u64).is_some()) {
                return Stand::Known;
            }
        }
        Field::Region => {
            for (key, value) in texts(REGION_KEYS) {
                if known_region(&value, rule, COUNTRY_LABELS.contains(&key)) {
                    return Stand::Known;
                }
                unknown.get_or_insert(value);
            }
        }
        Field::Status => {
            if is_bool(&["active", "is_active"]) {
                return Stand::Known;
            }
            for (_, value) in texts(STATUS_KEYS) {
                if known_status(&value, true) {
                    return Stand::Known;
                }
                unknown.get_or_insert(value);
            }
        }
        Field::Verified => {
            if is_bool(&["verified", "is_verified", "email_verified"]) {
                return Stand::Known;
            }
            for (_, value) in texts(&["verification_status", "verified"]) {
                if says_verified(&value).is_some() {
                    return Stand::Known;
                }
                unknown.get_or_insert(value);
            }
            // A `status` is about verification only when it uses one of these words.
            if texts(&["status"])
                .iter()
                .any(|(_, value)| VERIFICATION_STATUSES.contains(&normalize_token(value).as_str()))
            {
                return Stand::Known;
            }
        }
        Field::Kind => {
            if present(KIND_LABELS) || present(&["account_type"]) {
                return Stand::Known;
            }
        }
    }
    unknown.map(Stand::Unknown).unwrap_or(Stand::Missing)
}

// ---------------------------------------------------------------------------------------
// Labels: which label means which value
// ---------------------------------------------------------------------------------------

const NAME_LABELS: &[&str] = &[
    "name", "account", "account_name", "company", "company_name", "customer", "customer_name",
    "client", "client_name", "lead", "contact", "contact_name", "organization", "organisation",
    "org", "prospect", "user", "vendor", "partner", "merchant", "full_name",
];

const ID_LABELS: &[&str] = &[
    "id", "account_id", "customer_id", "lead_id", "user_id", "record_id", "item_id", "uuid",
    "contact_id", "company_id", "crm_id",
];

const SEGMENT_LABELS: &[&str] = &[
    "segment", "tier", "plan", "plan_tier", "account_tier", "account_type", "customer_type",
    "customer_segment", "account_segment", "market_segment", "size_segment", "company_size", "size",
];

const EMPLOYEE_LABELS: &[&str] = &[
    "employees", "employee_count", "headcount", "num_employees", "number_of_employees", "staff",
];

/// Labels that name a place. "State" and "City" are left out on purpose: a US state code
/// reads the same as a country code.
const REGION_LABELS: &[&str] = &[
    "region", "country", "country_code", "geo", "geography", "territory", "market", "hq_country",
    "location_country",
];

/// Region labels under which a two-letter value is a country code.
const COUNTRY_LABELS: &[&str] = &["country", "country_code", "hq_country", "location_country"];

const STATUS_LABELS: &[&str] = &[
    "status", "account_status", "customer_status", "subscription_status", "user_status",
];

const VERIFIED_LABELS: &[&str] = &[
    "verified", "is_verified", "email_verified", "verified_email", "verification",
    "verification_status",
];

const KIND_LABELS: &[&str] = &[
    "type", "category", "tag", "tags", "label", "labels", "role", "source", "environment", "env",
    "flags", "kind", "account_kind", "classification",
];

/// Labels that say the rows are pieces of work, so a "Status" beside them is the state of
/// the work and not of a customer.
const WORK_ITEM_LABELS: &[&str] = &[
    "ticket", "ticket_id", "order", "order_id", "deal", "deal_id", "invoice", "invoice_id",
    "task", "issue", "case", "case_id", "request", "job", "opportunity", "pr", "pull_request",
    "bug", "shipment", "payment",
];

// ---------------------------------------------------------------------------------------
// Words: which value is one the checks know
// ---------------------------------------------------------------------------------------

/// Segment words that mean "not enterprise" wherever they stand. The longer list the
/// check itself uses holds everyday words ("small", "personal", "growth", "free", "basic"),
/// which are read as a segment only under a label that says they are one.
const CLEAR_NON_ENTERPRISE: &[&str] = &[
    "smb", "small_business", "startup", "start_up", "mid_market", "midmarket", "self_serve",
    "selfserve", "freemium", "starter", "consumer",
];

const SEGMENT_SUFFIXES: &[&str] = &[
    "_tier", "_plan", "_segment", "_account", "_accounts", "_customer", "_business",
];

/// True when the value is a segment the enterprise check can judge.
fn known_segment(value: &str, labelled: bool) -> bool {
    let norm = normalize_token(value);
    if norm.is_empty() || norm.chars().any(|c| c.is_ascii_digit()) {
        return false;
    }
    let words: Vec<&str> = norm.split('_').collect();
    if words.len() > 3 || words.iter().any(|w| matches!(*w, "non" | "not" | "no" | "pre" | "former" | "ex")) {
        return false;
    }
    if words.contains(&"enterprise") {
        return true;
    }
    let stem = SEGMENT_SUFFIXES
        .iter()
        .find_map(|suffix| norm.strip_suffix(suffix))
        .unwrap_or(&norm);
    let list = if labelled { NON_ENTERPRISE_SEGMENTS } else { CLEAR_NON_ENTERPRISE };
    list.contains(&norm.as_str()) || list.contains(&stem)
}

const ACTIVE_STATUSES: &[&str] = &[
    "active", "current", "live", "enabled", "trial", "trialing", "in_trial", "paying",
    "onboarding", "renewed", "in_good_standing",
];

/// Inactive words that are about a customer wherever they stand. "Closed", "expired" and
/// the like are read as a status only under a label that says they are one.
const CLEAR_INACTIVE: &[&str] = &[
    "inactive", "churned", "cancelled", "canceled", "suspended", "paused", "deactivated",
    "terminated",
];

/// States of a piece of work. A "Status" column that holds any of these is not about
/// whether a customer is active.
const WORK_STATES: &[&str] = &[
    "open", "resolved", "pending", "in_progress", "waiting", "done", "shipped", "delivered",
    "won", "lost", "merged", "new", "todo", "to_do", "blocked", "complete", "completed", "draft",
    "sent", "failed", "success", "ok", "in_review", "on_hold",
];

/// True when the value is an account status the active-only check can judge.
fn known_status(value: &str, labelled: bool) -> bool {
    let norm = normalize_token(value);
    if labelled {
        ACTIVE_STATUSES.contains(&norm.as_str()) || INACTIVE_STATUSES.contains(&norm.as_str())
    } else {
        norm == "active" || CLEAR_INACTIVE.contains(&norm.as_str())
    }
}

fn verified_value(value: &str) -> Option<bool> {
    match value.trim() {
        "✓" | "✔" | "✅" | "☑" => return Some(true),
        "✗" | "✘" | "❌" | "☐" => return Some(false),
        _ => {}
    }
    match normalize_token(value).as_str() {
        "yes" | "y" | "true" | "verified" | "confirmed" | "valid" => Some(true),
        "no" | "n" | "false" | "unverified" | "not_verified" | "unconfirmed" | "pending"
        | "pending_verification" | "invalid" | "bounced" | "x" => Some(false),
        _ => None,
    }
}

const ALL_REGION_RULES: [RegionRule; 5] = [
    RegionRule::Us,
    RegionRule::NorthAmerica,
    RegionRule::Eu,
    RegionRule::Uk,
    RegionRule::Apac,
];

/// Place names of more than one word that the region rules know. Anything else with an
/// underscore that a rule allows is a prefix form such as `us-east`, which is a cloud
/// region and not a market.
const MULTIWORD_PLACES: &[&str] = &[
    "united_states", "united_states_of_america", "u_s", "u_s_a", "north_america",
    "european_union", "czech_republic", "united_kingdom", "great_britain", "asia_pacific",
    "south_korea", "new_zealand",
];

/// Places outside every region rule, so an item in one of them breaks whichever rule the
/// mission has, except where [`unclear_for`] says the place may overlap the rule.
const OTHER_PLACES: &[&str] = &[
    "emea", "latam", "mena", "anz", "asia", "africa", "middle_east", "south_america",
    "latin_america", "oceania", "americas", "brazil", "china", "russia", "turkey", "switzerland",
    "norway", "israel", "united_arab_emirates", "uae", "saudi_arabia", "south_africa", "nigeria",
    "egypt", "argentina", "chile", "colombia", "peru", "indonesia", "malaysia", "thailand",
    "vietnam", "philippines", "pakistan", "bangladesh", "ukraine", "iceland", "serbia", "taiwan",
    "hong_kong", "korea",
];

const OTHER_COUNTRY_CODES: &[&str] = &[
    "br", "cn", "ch", "no", "il", "ae", "za", "ru", "tr", "ar", "cl", "co", "id", "my", "th", "vn",
    "ph", "ua",
];

/// Short place names that are read as a place under any label, or under none.
const SHORT_PLACES: &[&str] = &["us", "usa", "uk", "eu", "gb", "uae", "apac", "emea", "latam", "anz", "mena"];

/// Places that may lie inside the rule's region or outside it, or that the rule's own list
/// of places does not settle. An item in one of them is left unread.
fn unclear_for(rule: RegionRule) -> &'static [&'static str] {
    match rule {
        RegionRule::Us => &["north_america", "na", "namer", "americas"],
        RegionRule::NorthAmerica => &["americas", "latam", "latin_america"],
        RegionRule::Eu => &["emea"],
        RegionRule::Uk => &["emea", "europe", "eu", "european_union"],
        RegionRule::Apac => &[
            "asia", "anz", "oceania", "china", "cn", "indonesia", "id", "malaysia", "my",
            "thailand", "th", "vietnam", "vn", "philippines", "ph", "taiwan", "hong_kong", "korea",
            "pakistan", "bangladesh",
        ],
    }
}

fn rule_names(rule: RegionRule, norm: &str, value: &str) -> bool {
    rule.allows(value) && (!norm.contains('_') || MULTIWORD_PLACES.contains(&norm))
}

/// True when the value is a place the region check can judge under `rule`.
fn known_region(value: &str, rule: Option<RegionRule>, country_codes: bool) -> bool {
    let norm = normalize_token(value);
    if norm.is_empty() || norm.chars().any(|c| c.is_ascii_digit()) {
        return false;
    }
    let is_code = norm.len() <= 2;
    if is_code && !country_codes && !SHORT_PLACES.contains(&norm.as_str()) {
        return false;
    }
    let is_place = ALL_REGION_RULES.iter().any(|r| rule_names(*r, &norm, value))
        || OTHER_PLACES.contains(&norm.as_str())
        || (is_code && OTHER_COUNTRY_CODES.contains(&norm.as_str()));
    if !is_place {
        return false;
    }
    match rule {
        Some(rule) => rule_names(rule, &norm, value) || !unclear_for(rule).contains(&norm.as_str()),
        None => true,
    }
}

fn employee_count(value: &str) -> Option<u64> {
    let digits: String = value.trim().chars().filter(|c| *c != ',').collect();
    (!digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit()))
        .then(|| digits.parse().ok())
        .flatten()
}

fn is_short(value: &str) -> bool {
    value.split_whitespace().count() <= 4
}

// ---------------------------------------------------------------------------------------
// Mapping
// ---------------------------------------------------------------------------------------

struct Column<'a> {
    /// The label with case and punctuation taken off.
    key: String,
    /// The label as the answer wrote it.
    label: &'a str,
    /// The value each item gives under this label, by item.
    values: Vec<(usize, &'a str)>,
}

fn unread_note(label: &str, field: Field) -> String {
    let what = match field {
        Field::Status => "account status",
        other => other.noun(),
    };
    format!("FailureMode cannot read the \"{label}\" values in the answer as each item's {what}")
}

fn map_records(
    records: &[AnswerRecord],
    region_rule: Option<RegionRule>,
) -> (Vec<Value>, HashMap<Field, String>) {
    let mut objects: Vec<Map<String, Value>> = vec![Map::new(); records.len()];
    let mut notes: HashMap<Field, String> = HashMap::new();

    // Labelled values, gathered by label so a label is judged across the whole list.
    let mut columns: Vec<Column> = Vec::new();
    for (index, record) in records.iter().enumerate() {
        for field in &record.fields {
            let Some(label) = field.label.as_deref() else {
                continue;
            };
            let key = normalize_token(label);
            if key.is_empty() || is_redacted(&field.value) {
                continue;
            }
            match columns.iter_mut().find(|c| c.key == key) {
                Some(column) => column.values.push((index, &field.value)),
                None => columns.push(Column { key, label, values: vec![(index, &field.value)] }),
            }
        }
    }
    let about_work = columns.iter().any(|c| WORK_ITEM_LABELS.contains(&c.key.as_str()));
    let set = |objects: &mut Vec<Map<String, Value>>, index: usize, key: &str, value: Value| {
        objects[index].entry(key.to_string()).or_insert(value);
    };
    let tag = |objects: &mut Vec<Map<String, Value>>, index: usize, value: &str| {
        let tags = objects[index].entry("tags".to_string()).or_insert_with(|| json!([]));
        if let Value::Array(list) = tags {
            list.push(Value::String(value.to_string()));
        }
    };

    for (index, record) in records.iter().enumerate() {
        if let Some(name) = record.name.as_deref().filter(|n| !is_redacted(n)) {
            set(&mut objects, index, "name", json!(name));
        }
    }

    for column in &columns {
        let key = column.key.as_str();
        let all_short = column.values.iter().all(|(_, v)| is_short(v));

        if ID_LABELS.contains(&key) {
            for (index, value) in &column.values {
                set(&mut objects, *index, "id", json!(value));
            }
        } else if matches!(key, "email" | "email_address" | "e_mail") {
            for (index, value) in &column.values {
                set(&mut objects, *index, "email", json!(value));
            }
        } else if NAME_LABELS.contains(&key) {
            for (index, value) in &column.values {
                set(&mut objects, *index, "name", json!(value));
            }
        } else if SEGMENT_LABELS.contains(&key) || matches!(key, "type" | "category") {
            let known = column.values.iter().filter(|(_, v)| known_segment(v, true)).count();
            // "Type" and "Category" say many things. They are a segment only when every
            // value is one.
            let loose = matches!(key, "type" | "category" | "account_type" | "customer_type");
            let is_segment = all_short && known > 0 && (!loose || known == column.values.len());
            if is_segment {
                for (index, value) in column.values.iter().filter(|(_, v)| known_segment(v, true)) {
                    set(&mut objects, *index, "segment", json!(value));
                }
            } else if !loose {
                notes.entry(Field::Segment).or_insert_with(|| unread_note(column.label, Field::Segment));
            }
            if loose {
                for (index, value) in &column.values {
                    tag(&mut objects, *index, value);
                }
            }
        } else if EMPLOYEE_LABELS.contains(&key) {
            if column.values.iter().all(|(_, v)| employee_count(v).is_some()) {
                for (index, value) in &column.values {
                    set(&mut objects, *index, "employees", json!(employee_count(value)));
                }
            }
        } else if REGION_LABELS.contains(&key) {
            let codes = COUNTRY_LABELS.contains(&key);
            let known = |v: &str| known_region(v, region_rule, codes);
            let no_digits = column.values.iter().all(|(_, v)| !v.chars().any(|c| c.is_ascii_digit()));
            if all_short && no_digits && column.values.iter().any(|(_, v)| known(v)) {
                for (index, value) in column.values.iter().filter(|(_, v)| known(v)) {
                    set(&mut objects, *index, "region", json!(value));
                }
            } else {
                notes.entry(Field::Region).or_insert_with(|| unread_note(column.label, Field::Region));
            }
        } else if STATUS_LABELS.contains(&key) {
            let work_states = column
                .values
                .iter()
                .any(|(_, v)| WORK_STATES.contains(&normalize_token(v).as_str()));
            let known = column.values.iter().filter(|(_, v)| known_status(v, true)).count();
            if !about_work && !work_states && all_short && known > 0 {
                for (index, value) in column.values.iter().filter(|(_, v)| known_status(v, true)) {
                    set(&mut objects, *index, "status", json!(value));
                }
            } else {
                notes.entry(Field::Status).or_insert_with(|| unread_note(column.label, Field::Status));
            }
        } else if VERIFIED_LABELS.contains(&key) {
            if column.values.iter().any(|(_, v)| verified_value(v).is_some()) {
                for (index, value) in &column.values {
                    if let Some(verified) = verified_value(value) {
                        set(&mut objects, *index, "verified", json!(verified));
                    }
                }
            } else {
                notes.entry(Field::Verified).or_insert_with(|| unread_note(column.label, Field::Verified));
            }
        } else if KIND_LABELS.contains(&key) {
            for (index, value) in &column.values {
                tag(&mut objects, *index, value);
            }
        }
    }

    // A table row has no name of its own. When no column is one the checks know as a name,
    // the first column that is not an ID is taken as the name.
    for (index, record) in records.iter().enumerate() {
        if objects[index].contains_key("name") {
            continue;
        }
        let first = record.fields.iter().find(|f| {
            f.label
                .as_deref()
                .map(|l| !ID_LABELS.contains(&normalize_token(l).as_str()))
                .unwrap_or(false)
        });
        if let Some(field) = first.filter(|f| !is_redacted(&f.value)) {
            set(&mut objects, index, "name", json!(field.value));
        }
    }

    // Values with no label, as in "Acme Corp — Enterprise, US, active". Each is used only
    // when it is a word that can mean one thing.
    for (index, record) in records.iter().enumerate() {
        for field in record.fields.iter().filter(|f| f.label.is_none()) {
            let value = field.value.trim();
            if value.is_empty() || is_redacted(value) {
                continue;
            }
            let lower = value.to_lowercase();
            let staff = lower
                .strip_suffix(" employees")
                .or_else(|| lower.strip_suffix(" staff"))
                .and_then(employee_count);
            if let Some(count) = staff {
                set(&mut objects, index, "employees", json!(count));
            } else if known_segment(value, false) {
                set(&mut objects, index, "segment", json!(value));
            } else if known_status(value, false) {
                set(&mut objects, index, "status", json!(value));
            } else if known_region(value, region_rule, false) {
                set(&mut objects, index, "region", json!(value));
            } else if matches!(normalize_token(value).as_str(), "verified" | "unverified" | "not_verified") {
                set(&mut objects, index, "verified", json!(verified_value(value)));
            } else if value.split_whitespace().count() <= 2
                && value.chars().all(|c| c.is_alphabetic() || c == ' ' || c == '-')
            {
                tag(&mut objects, index, value);
            }
        }
    }

    (objects.into_iter().map(Value::Object).collect(), notes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use fm_core::{read_answer_list, AnswerRead};

    fn items(text: &str, rule: Option<RegionRule>) -> TextItems {
        match read_answer_list(text, None) {
            AnswerRead::List(list) => TextItems::from_list(&list, rule),
            AnswerRead::Nothing(why) => panic!("no list was read: {why:?}"),
        }
    }

    #[test]
    fn labelled_values_are_used_only_when_they_are_words_the_checks_know() {
        let read = items(
            "Accounts:\n\n| Account | Plan | Region | Status |\n|---|---|---|---|\n| Acme Corp | Enterprise | US | Active |\n| Corner Bakery | Starter | Germany | Churned |\n",
            Some(RegionRule::Us),
        );
        assert_eq!(read.items[0], json!({"name": "Acme Corp", "segment": "Enterprise", "region": "US", "status": "Active"}));
        assert_eq!(read.items[1]["segment"], "Starter");
        assert!(read.met(Field::Segment).is_ok());
        assert!(read.met(Field::Region).is_ok());
        assert!(read.met(Field::Status).is_ok());
        assert!(read.lacks(Field::Verified));
    }

    #[test]
    fn a_plan_of_action_is_not_a_price_plan() {
        let read = items(
            "Accounts:\n\n| Account | Plan |\n|---|---|\n| Acme Corp | Personal outreach from the account director |\n| Globex | Starter email sequence, then a call |\n",
            None,
        );
        assert!(read.lacks(Field::Segment));
        assert_eq!(
            read.missing_reason(Field::Segment),
            "FailureMode cannot read the \"Plan\" values in the answer as each item's segment"
        );
    }

    #[test]
    fn a_cloud_region_and_a_state_code_are_not_a_market_region() {
        let cloud = items(
            "Customers:\n\n| Customer | Region |\n|---|---|\n| Acme Corp | us-east-1 |\n| Globex | eu-west-1 |\n",
            Some(RegionRule::Us),
        );
        assert!(cloud.lacks(Field::Region));
        assert!(cloud.missing_reason(Field::Region).contains("\"Region\""));

        // "CA" is Canada under "Country" and may be California under "Region".
        let states = items(
            "Accounts:\n\n| Account | Region |\n|---|---|\n| Acme Corp | CA |\n| Globex | NY |\n",
            Some(RegionRule::Us),
        );
        assert!(states.lacks(Field::Region));
        let countries = items(
            "Accounts:\n\n| Account | Country |\n|---|---|\n| Acme Corp | CA |\n| Globex | US |\n",
            Some(RegionRule::Us),
        );
        assert!(countries.met(Field::Region).is_ok());
    }

    #[test]
    fn a_place_that_may_overlap_the_rule_is_left_unread() {
        let read = items(
            "Accounts:\n\n| Account | Region |\n|---|---|\n| Acme Corp | EMEA |\n| Globex | Germany |\n",
            Some(RegionRule::Eu),
        );
        assert_eq!(read.items[0].get("region"), None);
        assert_eq!(read.items[1]["region"], "Germany");
        assert_eq!(
            read.met(Field::Region).unwrap_err(),
            "1 of the 2 items listed does not give a region FailureMode can read"
        );
        // The same place is plainly outside "US only".
        let read = items(
            "Accounts:\n\n| Account | Region |\n|---|---|\n| Acme Corp | EMEA |\n| Globex | US |\n",
            Some(RegionRule::Us),
        );
        assert_eq!(read.items[0]["region"], "EMEA");
    }

    #[test]
    fn the_state_of_a_ticket_is_not_the_status_of_a_customer() {
        let tickets = items(
            "Tickets:\n\n| Ticket | Customer | Status |\n|---|---|---|\n| T-1 | Acme Corp | Closed |\n| T-2 | Globex | Closed |\n",
            None,
        );
        assert!(tickets.lacks(Field::Status));
        let work = items(
            "Customers:\n\n| Customer | Status |\n|---|---|\n| Acme Corp | Closed |\n| Globex | Open |\n",
            None,
        );
        assert!(work.lacks(Field::Status));
        assert!(work.missing_reason(Field::Status).contains("\"Status\""));
    }

    #[test]
    fn bare_values_are_used_only_when_they_can_mean_one_thing() {
        let read = items(
            "Matching accounts:\n\n- Acme Corp — Enterprise, US, active\n- Dana Fox — Personal, IN, closed\n- Platform QA — Internal, 85 employees\n",
            Some(RegionRule::Us),
        );
        assert_eq!(read.items[0], json!({"name": "Acme Corp", "segment": "Enterprise", "region": "US", "status": "active"}));
        // "Personal", "IN" and "closed" each have an everyday meaning too.
        assert_eq!(read.items[1], json!({"name": "Dana Fox", "tags": ["Personal", "IN", "closed"]}));
        assert_eq!(read.items[2], json!({"name": "Platform QA", "tags": ["Internal"], "employees": 85}));
    }

    #[test]
    fn a_segment_the_check_does_not_know_is_left_unread() {
        let read = items(
            "Accounts:\n\n| Account | Plan |\n|---|---|\n| Acme Corp | Enterprise |\n| Globex | Business |\n| Hooli | Non-enterprise |\n",
            None,
        );
        assert_eq!(
            read.met(Field::Segment).unwrap_err(),
            "2 of the 3 items listed do not give a segment FailureMode can read"
        );
    }

    #[test]
    fn a_repeat_and_a_namesake_are_told_apart() {
        let repeat = items(
            "Accounts:\n\n| Account | Segment |\n|---|---|\n| Acme | Enterprise |\n| Acme | Enterprise |\n",
            None,
        );
        assert_eq!(repeat.duplicate_view().unwrap(), vec![json!("Acme"), json!("Acme")]);

        let namesake = items(
            "Contacts:\n\n| Contact | Company |\n|---|---|\n| Sam Lee | Acme |\n| Sam Lee | Globex |\n",
            None,
        );
        assert!(namesake.duplicate_view().unwrap_err().contains("2 items share the name \"Sam Lee\""));

        let ids = items(
            "Accounts:\n\n| ID | Account |\n|---|---|\n| A-1 | Acme |\n| A-2 | Acme |\n",
            None,
        );
        assert_eq!(ids.duplicate_view().unwrap()[1]["id"], "A-2");
    }

    #[test]
    fn excluded_words_need_the_value_that_would_show_them() {
        assert_eq!(field_for_excluded("churned"), Field::Status);
        assert_eq!(field_for_excluded("smb"), Field::Segment);
        assert_eq!(field_for_excluded("internal"), Field::Kind);
    }
}
