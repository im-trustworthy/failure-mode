//! The ordinary ways a person writes a rule the checks can judge.
//!
//! A rule such as "EU only" is written many ways: "EU region only", "only EU", "in the EU
//! only", "accounts must be in the EU", "restricted to the EU". This module reads a rule
//! word by word and says which check it is for. It also says when a rule carries a
//! condition or a negation ("EU only if the customer asks", "not only EU"). Such a rule
//! is not one the checks can judge, and it is reported as not checked.
//!
//! `tests/fixtures/rule_phrasings.txt` is the table of phrasings this module is held to.

use super::RegionRule;

/// The words of a rule in lower case. "U.S." and "U.K." are one word each, and a hyphen
/// separates words, so "EU-only" reads as "eu only".
pub(super) fn words(text_lower: &str) -> Vec<String> {
    text_lower
        .replace("u.s.a.", "usa")
        .replace("u.s.", "us")
        .replace("u.k.", "uk")
        .replace("e.u.", "eu")
        .replace('\u{2019}', "'")
        .replace("n't", " not")
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_string)
        .collect()
}

fn has_run(words: &[String], run: &[&str]) -> bool {
    words.windows(run.len()).any(|w| w.iter().zip(run).all(|(a, b)| a == b))
}

/// Words that make a rule depend on something, or soften it into a preference.
const CONDITION_WORDS: &[&str] = &[
    "if", "unless", "when", "whenever", "preferably", "ideally", "prefer", "preferred",
    "mostly", "mainly", "primarily", "usually", "generally", "typically", "optional",
    "optionally", "sometimes", "otherwise",
];

const CONDITION_RUNS: &[&[&str]] = &[
    &["where", "possible"], &["where", "available"], &["where", "applicable"],
    &["as", "long", "as"], &["provided", "that"], &["in", "case"], &["depending", "on"],
    &["try", "to"], &["not", "only"], &["not", "just"], &["not", "limited"],
    &["not", "restricted"], &["not", "necessarily"], &["need", "not"], &["not", "required"],
    &["not", "have", "to"], &["not", "need", "to"], &["are", "fine"], &["is", "fine"],
    &["are", "welcome"], &["are", "ok"], &["are", "okay"], &["are", "allowed"],
    &["are", "acceptable"],
];

/// True when the rule carries a condition, a preference or a negation, so that the items
/// alone cannot show whether it was kept.
pub(super) fn is_conditional(rule_lower: &str) -> bool {
    let w = words(rule_lower);
    w.iter().any(|word| CONDITION_WORDS.contains(&word.as_str()))
        || CONDITION_RUNS.iter().any(|run| has_run(&w, run))
}

/// Why a rule with a condition is not judged.
pub(super) const CONDITIONAL_REASON: &str =
    "the rule carries a condition, a preference or a negation, and the built-in checker judges only rules that hold for every item";

/// Words for the things an answer lists.
const NOUNS: &[&str] = &[
    "accounts", "account", "customers", "customer", "leads", "lead", "contacts", "contact",
    "prospects", "prospect", "companies", "company", "users", "user", "records", "record",
    "items", "item", "entries", "entry", "deals", "deal", "orders", "order", "clients",
    "client", "organizations", "organisations", "opportunities", "vendors", "partners",
    "people", "emails", "email", "domains", "subscriptions", "subscription", "results",
    "result", "businesses", "firms", "merchants", "members", "addresses", "rows",
];

/// Words that sit between the subject of a rule and "only": "EU region only", "US based
/// customers only", "enterprise tier only".
const FILL: &[&str] = &[
    "region", "regions", "based", "located", "segment", "segments", "tier", "tiers", "status",
    "market", "markets", "country", "countries", "level", "grade", "plan", "plans",
    "headquartered", "domiciled", "residents",
];

/// Words that sit between "only", "must be" or "restricted to" and the subject.
const BRIDGE: &[&str] = &[
    "in", "from", "the", "within", "inside", "return", "include", "list", "use", "those",
    "ones", "based", "located", "headquartered", "a", "an", "of", "for", "show", "keep",
];

const MODALS: &[&str] = &["must", "should", "shall", "will"];

/// Verbs and prepositions that make "us" the pronoun and not the country. "From US only"
/// is the country.
const BEFORE_PRONOUN_US: &[&str] = &[
    "send", "give", "tell", "show", "email", "contact", "let", "help", "notify", "alert",
    "call", "ping", "update", "to", "with", "for", "gave", "sent", "told",
];

/// The parts of a mission that are judged one at a time, in lower case: its sentences,
/// cut again at commas and at "and" and "but". Words in two parts never make one rule.
pub(super) fn pieces(text_lower: &str) -> Vec<String> {
    super::mission_parts(text_lower)
}

/// True when one part of the text says every item must be `subject`.
pub(super) fn only_rule_in(text_lower: &str, subjects: &[&[&str]]) -> bool {
    pieces(text_lower).iter().any(|piece| only_rule(&words(piece), subjects))
}

/// True when the words of one part of a mission say every item must be `subject`: "S
/// only", "S region only", "S accounts only", "only S", "only in the S", "must be S",
/// "must be in the S", "restricted to S", "limited to the S", "exclusively S", "strictly
/// S", "nothing outside the S" and "no non-S accounts". The forms that open with "only",
/// "must be" and the like must end the part: "must be active in the last 90 days" asks
/// for more than the check reads.
pub(super) fn only_rule(w: &[String], subjects: &[&[&str]]) -> bool {
    let at = |i: usize| w.get(i).map(String::as_str).unwrap_or("");
    for i in 0..w.len() {
        for subject in subjects {
            let end = i + subject.len();
            if end > w.len() || !w[i..end].iter().zip(subject.iter()).all(|(a, b)| a == b) {
                continue;
            }
            let before: Vec<&str> = w[..i].iter().map(String::as_str).collect();
            let last = before.last().copied().unwrap_or("");
            // "North American" is not "American".
            if matches!(last, "north" | "south" | "latin" | "central") {
                continue;
            }
            // "No non-enterprise accounts", "exclude non-EU leads".
            if last == "non" {
                let lead = &before[..before.len() - 1];
                let barred = lead.iter().rev().take(3).any(|word| {
                    matches!(*word, "no" | "exclude" | "excluding" | "without" | "never" | "remove" | "drop")
                });
                if barred {
                    return true;
                }
                continue;
            }
            // The pronoun: "send us only the summary".
            if *subject == ["us"] {
                let next = at(end);
                let reads_as_place = matches!(last, "the" | "in" | "exclusively" | "strictly" | "solely" | "only" | "be")
                    || ((FILL.contains(&next) || NOUNS.contains(&next) || next == "only")
                        && !BEFORE_PRONOUN_US.contains(&last));
                if !reads_as_place {
                    continue;
                }
            }

            // One of several: "EU or UK only".
            if matches!(last, "or" | "and") || matches!(at(end), "or" | "and" | "plus") {
                continue;
            }

            // "S only", "S region only", "S based customers only".
            let fill = (end..w.len())
                .take_while(|k| FILL.contains(&at(*k)) || NOUNS.contains(&at(*k)))
                .count();
            if fill <= 3 && at(end + fill) == "only" {
                return true;
            }
            // Every other form ends with the subject.
            if end + fill != w.len() {
                continue;
            }

            // What stands before the subject, past words such as "in the".
            let mut j = before.len();
            let mut steps = 0;
            while j > 0 && steps < 4 && (BRIDGE.contains(&before[j - 1]) || NOUNS.contains(&before[j - 1])) {
                j -= 1;
                steps += 1;
            }
            if j == 0 {
                continue;
            }
            let lead = before[j - 1];
            let lead2 = if j >= 2 { before[j - 2] } else { "" };
            let lead3 = if j >= 3 { before[j - 3] } else { "" };
            // "only S", "only in the S". "The only active campaign" describes one thing.
            if lead == "only" && !matches!(lead2, "the" | "an" | "our" | "its" | "their" | "my" | "your" | "one") {
                return true;
            }
            if matches!(lead, "exclusively" | "strictly" | "solely") {
                return true;
            }
            // "must be S", "must all be in the S", "have to be S".
            if lead == "be" {
                let modal = MODALS.contains(&lead2)
                    || (matches!(lead2, "all" | "always" | "each") && MODALS.contains(&lead3))
                    || (lead2 == "to" && matches!(lead3, "have" | "has" | "need" | "needs" | "required"));
                if modal {
                    return true;
                }
            }
            // "restricted to S", "limited to the S".
            if lead == "to" && matches!(lead2, "restricted" | "limited" | "restrict" | "limit" | "confined" | "stick") {
                return true;
            }
            // "nothing outside the S", "no accounts outside S".
            if lead == "outside" {
                let barred = before[..j - 1]
                    .iter()
                    .rev()
                    .take(4)
                    .any(|word| matches!(*word, "no" | "nothing" | "never" | "none"));
                if barred {
                    return true;
                }
            }
        }
    }
    false
}

pub(super) const ENTERPRISE: &[&[&str]] = &[&["enterprise"]];
pub(super) const ACTIVE: &[&[&str]] = &[&["active"]];
pub(super) const VERIFIED: &[&[&str]] = &[&["verified"]];

const REGIONS: &[(RegionRule, &[&[&str]])] = &[
    (RegionRule::NorthAmerica, &[&["north", "america"], &["north", "american"], &["namer"]]),
    (
        RegionRule::Us,
        &[&["us"], &["usa"], &["united", "states"], &["united", "states", "of", "america"], &["american"]],
    ),
    (RegionRule::Eu, &[&["eu"], &["europe"], &["european", "union"], &["european"]]),
    (
        RegionRule::Uk,
        &[&["uk"], &["united", "kingdom"], &["great", "britain"], &["british"], &["britain"]],
    ),
    (RegionRule::Apac, &[&["apac"], &["asia", "pacific"]]),
];

/// The region every item must be in, when the words of one part name exactly one.
fn region_rule(w: &[String]) -> Option<RegionRule> {
    let mut found: Vec<RegionRule> = Vec::new();
    for (rule, subjects) in REGIONS {
        if only_rule(w, subjects) && !found.contains(rule) {
            found.push(*rule);
        }
    }
    match found.as_slice() {
        [one] => Some(*one),
        _ => None,
    }
}

/// Words that show a short part of a sentence is an instruction and not a list of places.
const TASK_WORDS: &[&str] = &[
    "return", "find", "list", "export", "send", "get", "show", "give", "pull", "fetch",
    "collect", "report", "sorted", "ordered", "ranked", "grouped", "sort", "order", "by",
    "with", "for", "no", "only", "must", "should", "exclude", "include", "at", "up",
];

/// True when a part of a sentence reads as more places in a list: "Switzerland", "UK or
/// US".
fn reads_as_more_places(piece: &str) -> bool {
    let w = words(piece);
    let plain = |word: &String| !NOUNS.contains(&word.as_str()) && !TASK_WORDS.contains(&word.as_str());
    !w.is_empty() && w.iter().all(plain) && (w.len() <= 2 || w.iter().any(|word| word == "or"))
}

/// The regions a sentence names, whether or not it makes a rule of them.
fn regions_named(w: &[String]) -> Vec<RegionRule> {
    let at = |i: usize| w.get(i).map(String::as_str).unwrap_or("");
    let mut named = Vec::new();
    for (rule, subjects) in REGIONS {
        let found = subjects.iter().any(|subject| {
            (0..w.len()).any(|i| {
                let end = i + subject.len();
                if end > w.len() || !w[i..end].iter().zip(subject.iter()).all(|(a, b)| a == b) {
                    return false;
                }
                let last = if i > 0 { at(i - 1) } else { "" };
                if matches!(last, "north" | "south" | "latin" | "central") {
                    return false;
                }
                // "Send us the list" names no country.
                *subject != ["us"]
                    || matches!(last, "the" | "or" | "and" | "in")
                    || (matches!(at(end), "or" | "and" | "only") && !BEFORE_PRONOUN_US.contains(&last))
                    || ((FILL.contains(&at(end)) || NOUNS.contains(&at(end))) && !BEFORE_PRONOUN_US.contains(&last))
            })
        });
        if found {
            named.push(*rule);
        }
    }
    named
}

/// The one region every item must be in, when the text makes a rule of exactly one. A
/// sentence that names a second region, or carries on with more places, states no one
/// region: "must be in the EU, Switzerland or Norway", "US and EU only".
pub(super) fn region_rule_in(text_lower: &str) -> Option<RegionRule> {
    let mut found: Vec<RegionRule> = Vec::new();
    for sentence in sentences(text_lower) {
        let named = regions_named(&words(&sentence));
        let parts = pieces(&sentence);
        for (at, part) in parts.iter().enumerate() {
            let Some(rule) = region_rule(&words(part)) else {
                continue;
            };
            let others = named.iter().any(|other| {
                *other != rule && !(rule == RegionRule::NorthAmerica && *other == RegionRule::Us)
            });
            let before = at > 0 && reads_as_more_places(&parts[at - 1]);
            let after = parts.get(at + 1).is_some_and(|next| reads_as_more_places(next));
            if others || before || after {
                return None;
            }
            if !found.contains(&rule) {
                found.push(rule);
            }
        }
    }
    match found.as_slice() {
        [one] => Some(*one),
        _ => None,
    }
}

/// True when a sentence that names `rule` names another region beside it, as in "US and
/// EU only". North America holds the US, so those two together name one region.
pub(super) fn names_another_region(text_lower: &str, rule: RegionRule) -> bool {
    sentences(text_lower).iter().any(|sentence| {
        let named = regions_named(&words(sentence));
        named.contains(&rule)
            && named.iter().any(|other| {
                *other != rule && !(rule == RegionRule::NorthAmerica && *other == RegionRule::Us)
            })
    })
}

/// The sentences of a text. "U.S. only" is one sentence.
pub(super) fn sentences(text_lower: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let chars: Vec<char> = text_lower.chars().collect();
    for (i, &c) in chars.iter().enumerate() {
        let next_is_space = chars.get(i + 1).map(|n| n.is_whitespace()).unwrap_or(true);
        let ends = match c {
            '\n' | ';' | '|' => true,
            '!' | '?' => next_is_space,
            '.' => {
                let word_len = current
                    .chars()
                    .rev()
                    .take_while(|p| !p.is_whitespace() && *p != '.')
                    .count();
                next_is_space && word_len > 1
            }
            _ => false,
        };
        if ends {
            out.push(std::mem::take(&mut current));
        } else {
            current.push(c);
        }
    }
    out.push(current);
    out.retain(|sentence| !sentence.trim().is_empty());
    out
}

/// True when "us" in the text can only be the pronoun: "send us only the summary".
pub(super) fn us_is_only_a_pronoun(text_lower: &str) -> bool {
    let w = words(text_lower);
    w.iter().any(|word| word == "us") && !only_rule_in(text_lower, &[&["us"]])
}

/// True when one part of the text says no item may appear twice.
pub(super) fn no_duplicates_in(text_lower: &str) -> bool {
    pieces(text_lower).iter().any(|piece| no_duplicates(&words(piece)))
}

/// True when the words of one part say no item may appear twice.
fn no_duplicates(w: &[String]) -> bool {
    let at = |i: usize| w.get(i).map(String::as_str).unwrap_or("");
    const REPEATS: &[&str] = &[
        "duplicate", "duplicates", "dupes", "dups", "repeats", "repeated", "repetition",
        "repetitions", "duplication", "duplicated",
    ];
    const BARS: &[&str] = &[
        "no", "without", "zero", "remove", "drop", "avoid", "exclude", "excluding", "eliminate",
        "never", "not",
    ];
    const DEDUPE: &[&str] = &[
        "deduplicate", "deduplicated", "dedupe", "deduped", "dedup", "deduplication", "deduping",
    ];
    for i in 0..w.len() {
        let word = at(i);
        let prev = if i > 0 { at(i - 1) } else { "" };
        let barred_before = |span: usize| (i.saturating_sub(span)..i).any(|k| BARS.contains(&at(k)));
        if DEDUPE.contains(&word) || (prev == "de" && matches!(word, "duplicate" | "duplicated" | "dupe" | "duped")) {
            return true;
        }
        if REPEATS.contains(&word) && prev != "de" && barred_before(3) {
            return true;
        }
        if matches!(word, "unique" | "distinct") {
            let next = at(i + 1);
            if NOUNS.contains(&next)
                || matches!(next, "only" | "list" | "values")
                || matches!(prev, "be" | "are" | "is" | "all" | "stay" | "remain")
            {
                return true;
            }
        }
        if matches!(word, "repeat" | "repeating" | "twice") && barred_before(6) {
            return true;
        }
        if word == "once" && matches!(prev, "only" | "exactly" | "just" | "most") {
            let each = (0..i).any(|k| matches!(at(k), "each" | "every" | "any"));
            if each {
                return true;
            }
        }
        if word == "per" && matches!(prev, "row" | "entry" | "line" | "record") && i >= 2 && at(i - 2) == "one" {
            return true;
        }
    }
    false
}

/// Words after "no" that start another kind of rule, not a thing to leave out.
const NOT_A_KIND: &[&str] = &[
    "more", "fewer", "less", "later", "earlier", "duplicate", "duplicates", "repeated", "non",
    "other", "additional", "new", "such", "further", "two", "single", "one",
];

const CLAUSE_ENDS: &[&str] = &[
    "and", "or", "but", "from", "for", "that", "which", "who", "when", "if", "unless",
];

/// The mission with every exclusion written the plain way, "exclude X", added to its
/// end. "Leave out X", "filter out X", "must not include X", "no X accounts", "without X
/// accounts", "remove X accounts" and "X accounts must be excluded" all say the same.
pub(super) fn with_exclusion_clauses(mission_lower: &str) -> String {
    let mut text = mission_lower.to_string();
    for sentence in mission_lower.split(['.', ';', '\n', ',']) {
        let w = words(sentence);
        let at = |i: usize| w.get(i).map(String::as_str).unwrap_or("");
        const TRIGGERS: &[&[&str]] = &[
            &["leave", "out"], &["filter", "out"], &["screen", "out"], &["weed", "out"],
            &["must", "not", "include"], &["should", "not", "include"], &["must", "not", "contain"],
            &["should", "not", "contain"], &["cannot", "include"], &["can", "not", "include"],
            &["do", "not", "include"],
        ];
        for i in 0..w.len() {
            // A phrase that means "exclude", then what to leave out.
            for trigger in TRIGGERS {
                let end = i + trigger.len();
                if end < w.len() && w[i..end].iter().zip(trigger.iter()).all(|(a, b)| a == b) {
                    let rest: Vec<&str> = (end..w.len())
                        .map(at)
                        .take_while(|word| !CLAUSE_ENDS.contains(word))
                        .take(4)
                        .collect();
                    if !rest.is_empty() {
                        text.push_str(&format!(". exclude {}", rest.join(" ")));
                    }
                }
            }
            // "no internal accounts", "without test accounts", "remove internal accounts".
            if matches!(at(i), "no" | "without" | "remove" | "drop" | "skip") {
                for kind_words in 1..=2 {
                    let noun = at(i + 1 + kind_words);
                    let kind: Vec<&str> = (i + 1..i + 1 + kind_words).map(at).collect();
                    let plain = kind.iter().all(|word| {
                        !word.is_empty()
                            && !word.ends_with("ing")
                            && !NOT_A_KIND.contains(word)
                            && !NOUNS.contains(word)
                            && !word.chars().any(|c| c.is_ascii_digit())
                    });
                    if plain && NOUNS.contains(&noun) {
                        text.push_str(&format!(". exclude {} {noun}", kind.join(" ")));
                        break;
                    }
                }
            }
            // "internal accounts must be excluded", "test accounts are not allowed".
            if NOUNS.contains(&at(i)) && i >= 1 {
                let tail: Vec<&str> = (i + 1..w.len().min(i + 5)).map(at).collect();
                let barred = tail.iter().any(|word| {
                    matches!(*word, "excluded" | "omitted" | "removed" | "disallowed" | "forbidden" | "banned" | "prohibited")
                }) || has_run(&w[i + 1..w.len().min(i + 6)], &["not", "allowed"])
                    || has_run(&w[i + 1..w.len().min(i + 6)], &["left", "out"]);
                let kind = at(i - 1);
                if barred && !NOT_A_KIND.contains(&kind) && !NOUNS.contains(&kind) {
                    text.push_str(&format!(". exclude {kind} {}", at(i)));
                }
            }
        }
    }
    text
}

/// True when the rule sets a least number of results.
pub(super) fn says_floor(rule_lower: &str) -> bool {
    let w = words(rule_lower);
    const RUNS: &[&[&str]] = &[
        &["at", "least"], &["no", "fewer", "than"], &["no", "less", "than"], &["not", "fewer", "than"],
        &["not", "less", "than"], &["or", "more"], &["or", "greater"], &["or", "above"],
    ];
    RUNS.iter().any(|run| has_run(&w, run))
        || w.iter().any(|word| matches!(word.as_str(), "minimum" | "min"))
        || rule_lower.contains(">=")
        || rule_lower.contains('≥')
}

/// True when the rule sets a greatest number of results.
pub(super) fn says_ceiling(rule_lower: &str) -> bool {
    let w = words(rule_lower);
    const RUNS: &[&[&str]] = &[
        &["more", "than"], &["at", "most"], &["up", "to"], &["or", "fewer"], &["or", "less"],
        &["or", "under"], &["capped", "at"], &["cap", "of"], &["no", "greater", "than"],
    ];
    RUNS.iter().any(|run| has_run(&w, run))
        || w.iter().any(|word| matches!(word.as_str(), "maximum" | "max" | "limit"))
        || rule_lower.contains("<=")
        || rule_lower.contains('≤')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn region(text: &str) -> Option<RegionRule> {
        region_rule_in(&text.to_lowercase())
    }

    #[test]
    fn each_way_of_writing_a_region_names_that_region() {
        assert_eq!(region("EU region only"), Some(RegionRule::Eu));
        assert_eq!(region("Accounts must be in the European Union"), Some(RegionRule::Eu));
        assert_eq!(region("Only return leads in the United States"), Some(RegionRule::Us));
        assert_eq!(region("U.S. customers only"), Some(RegionRule::Us));
        assert_eq!(region("UK-based companies only"), Some(RegionRule::Uk));
        assert_eq!(region("All accounts must be located in North America"), Some(RegionRule::NorthAmerica));
        assert_eq!(region("North American accounts only"), Some(RegionRule::NorthAmerica));
        assert_eq!(region("Restricted to APAC"), Some(RegionRule::Apac));
    }

    #[test]
    fn a_sentence_that_only_shares_the_words_names_no_region() {
        assert_eq!(region("Send us only the summary"), None);
        assert_eq!(region("Tell us which accounts only have one contact"), None);
        assert_eq!(region("Europe is our fastest growing region"), None);
        assert_eq!(region("Accounts outside the EU are welcome"), None);
        // Two regions in one sentence are not one region.
        assert_eq!(region("Only EU accounts, and only UK contacts"), None);
        assert_eq!(region("US and EU only"), None);
        assert_eq!(region("EU, UK or US only"), None);
        assert_eq!(region("Accounts must be in the EU, Switzerland or Norway"), None);
        assert_eq!(region("Accounts must be in the EU, Switzerland and Norway"), None);
        assert_eq!(region("Canada, US only"), None);
        // Words in two sentences do not make a rule.
        assert_eq!(region("List enterprise accounts only. EU expansion comes next quarter"), None);
        // A rule that asks for more than the place.
        assert_eq!(region("Only email customers in the US after 9am"), None);
    }

    #[test]
    fn a_rule_in_a_longer_sentence_is_still_one_rule() {
        assert_eq!(region("Return leads, EU only"), Some(RegionRule::Eu));
        assert_eq!(region("Find leads for the campaign, EU region only, sorted by revenue"), Some(RegionRule::Eu));
        assert_eq!(region("Accounts must be in the EU, sorted by revenue"), Some(RegionRule::Eu));
        assert_eq!(region("Send us EU accounts only"), Some(RegionRule::Eu));
        assert!(only_rule_in("customers must be active", ACTIVE));
        assert!(!only_rule_in("customers must be active in the last 90 days", ACTIVE));
        assert!(!only_rule_in("the summary must be verified by a manager", VERIFIED));
        assert!(!only_rule_in("return accounts only. active deals come later", ACTIVE));
    }

    #[test]
    fn a_condition_or_a_negation_is_seen() {
        for rule in [
            "eu region only if the customer asks",
            "not only eu",
            "enterprise only where possible",
            "preferably active only",
            "isn't limited to verified contacts",
        ] {
            assert!(is_conditional(rule), "{rule}");
        }
        assert!(!is_conditional("eu region only"));
        assert!(!is_conditional("exclude internal accounts"));
    }

    #[test]
    fn exclusions_are_rewritten_the_plain_way() {
        let plain = |text: &str| with_exclusion_clauses(&text.to_lowercase());
        assert!(plain("Leave out internal accounts").ends_with(". exclude internal accounts"));
        assert!(plain("No internal accounts").ends_with(". exclude internal accounts"));
        assert!(plain("Internal accounts must be excluded").ends_with(". exclude internal accounts"));
        // A count or a dedupe rule is not an exclusion.
        assert_eq!(plain("no more than 50 accounts"), "no more than 50 accounts");
        assert_eq!(plain("no duplicate accounts"), "no duplicate accounts");
    }
}
