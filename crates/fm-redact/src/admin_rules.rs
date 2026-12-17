//! Turns an admin's fake example into a stored scrub rule.
//!
//! The example itself is never written into the rule. The dashboard shows `summary`.

use fm_core::ScrubRule;
use regex::Regex;

use crate::config::RedactError;
use crate::detectors::PLACEHOLDER_SENSITIVE_FIELD;

const MAX_EXAMPLE_LEN: usize = 400;
const MAX_LABEL_LEN: usize = 80;

/// Builds a [`ScrubRule`] from a label and an example.
///
/// `kind` is `field_name`, `secret_example`, `phrase`, or `auto`.
/// `secret_example` becomes a `prefix` or `url` rule depending on the example.
/// The returned rule has an empty `id`; the caller assigns one.
pub fn derive_scrub_rule(label: &str, kind: &str, example: &str) -> Result<ScrubRule, RedactError> {
    let label = clean_label(label)?;
    let example = example.trim();
    if example.is_empty() {
        return Err(RedactError::InvalidScrubExample(
            "Paste a field name, a fake key, or a phrase.".into(),
        ));
    }
    if example.len() > MAX_EXAMPLE_LEN {
        return Err(RedactError::InvalidScrubExample(
            "That example is too long. Use a short fake key, field name, or phrase.".into(),
        ));
    }
    if example.contains("[REDACTED:") {
        return Err(RedactError::InvalidScrubExample(
            "Paste a fake example, not a redaction placeholder.".into(),
        ));
    }

    let requested = kind.trim().to_ascii_lowercase();
    let derived = match requested.as_str() {
        "field_name" => derive_field(&label, example)?,
        "phrase" => derive_phrase(&label, example)?,
        "secret_example" => derive_secret(&label, example)?,
        "auto" | "" => derive_auto(&label, example)?,
        other => {
            return Err(RedactError::InvalidScrubExample(format!(
                "Unknown rule kind '{other}'. Use field_name, secret_example, or phrase."
            )));
        }
    };

    if derived.kind != "field_name" {
        Regex::new(&derived.pattern).map_err(|err| {
            RedactError::InvalidScrubExample(format!(
                "Could not turn that example into a safe pattern: {err}"
            ))
        })?;
    }

    Ok(derived)
}

fn derive_auto(label: &str, example: &str) -> Result<ScrubRule, RedactError> {
    if example.contains("://") {
        return derive_url(label, example);
    }
    if example.split_whitespace().count() >= 2 {
        return derive_phrase(label, example);
    }
    if looks_like_field_name(example) && !looks_like_prefixed_secret(example) {
        return derive_field(label, example);
    }
    derive_secret(label, example)
}

fn derive_field(label: &str, example: &str) -> Result<ScrubRule, RedactError> {
    if !looks_like_field_name(example) {
        return Err(RedactError::InvalidScrubExample(
            "A field name is one word such as db_password or vault_pin, with no spaces.".into(),
        ));
    }
    // A field-name rule stores and shows the name as typed, so a pasted key must never
    // become one. The message does not repeat the value.
    if looks_like_random_value(example) {
        return Err(RedactError::InvalidScrubExample(
            "This looks like a key or token, not a field name, so it was not saved or shown. Type the name of the JSON field that holds the value, such as db_password, or paste a fake key that starts with a prefix such as whsec_.".into(),
        ));
    }
    Ok(ScrubRule {
        id: String::new(),
        label: label.to_string(),
        kind: "field_name".into(),
        pattern: example.to_string(),
        placeholder: PLACEHOLDER_SENSITIVE_FIELD.to_string(),
        summary: format!(
            "Values under \"{example}\" are removed, including the same name with different capitalization or punctuation."
        ),
    })
}

fn derive_secret(label: &str, example: &str) -> Result<ScrubRule, RedactError> {
    if example.contains("://") {
        return derive_url(label, example);
    }
    derive_prefix(label, example)
}

fn derive_prefix(label: &str, example: &str) -> Result<ScrubRule, RedactError> {
    let token = example.trim();
    if token.chars().any(char::is_whitespace) {
        return Err(RedactError::InvalidScrubExample(
            "A fake key should be one token, such as whsec_fakeExampleKey123.".into(),
        ));
    }
    let Some((prefix, tail)) = split_prefix(token) else {
        return Err(RedactError::InvalidScrubExample(
            "This example has no stable prefix. Paste a fake key that starts with a prefix such as whsec_ or rk_live_, or add the JSON field name instead.".into(),
        ));
    };
    let min_tail = 8.min(tail.len()).max(6);
    let pattern = format!(r"{}[A-Za-z0-9]{{{},}}", regex::escape(&prefix), min_tail);
    Ok(ScrubRule {
        id: String::new(),
        label: label.to_string(),
        kind: "prefix".into(),
        pattern,
        placeholder: "[REDACTED:CUSTOM]".into(),
        summary: format!(
            "Tokens that start with {prefix} and continue for at least {min_tail} letters or digits are removed."
        ),
    })
}

fn derive_url(label: &str, example: &str) -> Result<ScrubRule, RedactError> {
    let rest = example.trim();
    let Some(scheme_end) = rest.find("://") else {
        return Err(RedactError::InvalidScrubExample(
            "A URL example needs a scheme, such as https://.".into(),
        ));
    };
    let after = &rest[scheme_end + 3..];
    let (host_raw, pathq) = after.split_once('/').unwrap_or((after, ""));
    let host = host_raw.split('@').next_back().unwrap_or(host_raw);
    let host = host.split(':').next().unwrap_or(host);
    if host.is_empty() || !host.contains('.') {
        return Err(RedactError::InvalidScrubExample(
            "Paste a full URL whose host includes a domain.".into(),
        ));
    }
    let path = pathq.split(['?', '#']).next().unwrap_or("");
    let segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    if segments.is_empty() {
        return Err(RedactError::InvalidScrubExample(
            "Paste a URL that includes the secret in the path, not only the host.".into(),
        ));
    }

    let mut pattern = String::from(r"https?://");
    pattern.push_str(&regex::escape(host));
    for seg in &segments {
        pattern.push('/');
        if is_stable_path_segment(seg) {
            pattern.push_str(&regex::escape(seg));
        } else {
            pattern.push_str(r"[A-Za-z0-9_\-]{6,}");
        }
    }
    if pathq.contains('?') {
        pattern.push_str(r"(?:\?[^\s]+)?");
    }

    Ok(ScrubRule {
        id: String::new(),
        label: label.to_string(),
        kind: "url".into(),
        pattern,
        placeholder: "[REDACTED:CUSTOM]".into(),
        summary: format!("URLs on {host} with this path shape are removed."),
    })
}

fn derive_phrase(label: &str, example: &str) -> Result<ScrubRule, RedactError> {
    let words: Vec<&str> = example.split_whitespace().collect();
    if words.len() < 2 {
        return Err(RedactError::InvalidScrubExample(
            "A phrase needs at least two words.".into(),
        ));
    }
    let body = words
        .iter()
        .map(|word| regex::escape(word))
        .collect::<Vec<_>>()
        .join(r"\s+");
    let pattern = format!(r"(?i)(?:{body})");
    Ok(ScrubRule {
        id: String::new(),
        label: label.to_string(),
        kind: "phrase".into(),
        pattern,
        placeholder: "[REDACTED:CUSTOM]".into(),
        summary: format!(
            "An exact phrase of {} words is removed, ignoring letter case. The phrase itself is not shown here.",
            words.len()
        ),
    })
}

fn split_prefix(token: &str) -> Option<(String, &str)> {
    let parts: Vec<&str> = token.split(['_', '-']).filter(|s| !s.is_empty()).collect();
    if parts.len() < 2 {
        return None;
    }
    let tail = *parts.last()?;
    if tail.len() < 6 || !tail.chars().all(|c| c.is_ascii_alphanumeric()) {
        return None;
    }
    let head = &parts[..parts.len() - 1];
    if !head
        .iter()
        .all(|seg| !seg.is_empty() && seg.chars().all(|c| c.is_ascii_alphabetic()))
    {
        return None;
    }
    if token.len() <= tail.len() {
        return None;
    }
    let prefix = &token[..token.len() - tail.len()];
    if !(prefix.ends_with('_') || prefix.ends_with('-')) {
        return None;
    }
    Some((prefix.to_string(), tail))
}

fn looks_like_prefixed_secret(example: &str) -> bool {
    split_prefix(example.trim()).is_some()
}

fn looks_like_field_name(example: &str) -> bool {
    let s = example.trim();
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    first.is_ascii_alphabetic()
        && s.len() <= 80
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.')
}

/// Whether a single token reads as machine-made rather than as a name a person chose.
///
/// A name is built from words: `db_password`, `vaultPin`, `sha256Fingerprint`. A key is
/// not: its letters come in runs of one or two between digits and changes of case, or in
/// one long run with almost no vowels. Short tokens are never judged.
fn looks_like_random_value(example: &str) -> bool {
    let token = example.trim();
    let letters_and_digits = token.chars().filter(char::is_ascii_alphanumeric).count();
    if letters_and_digits < 12 {
        return false;
    }

    // Split into words the way a reader would: at punctuation, at digits, and where a
    // lower-case letter is followed by an upper-case one.
    let mut words: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut previous: Option<char> = None;
    for c in token.chars() {
        let starts_new_word = match previous {
            Some(p) => p.is_ascii_lowercase() && c.is_ascii_uppercase(),
            None => false,
        };
        if (!c.is_ascii_alphabetic() || starts_new_word) && !current.is_empty() {
            words.push(std::mem::take(&mut current));
        }
        if c.is_ascii_alphabetic() {
            current.push(c);
        }
        previous = Some(c);
    }
    if !current.is_empty() {
        words.push(current);
    }

    let digits = token.chars().filter(char::is_ascii_digit).count();
    let letters: usize = words.iter().map(String::len).sum();
    if letters == 0 {
        return true;
    }

    // Letters broken into many short runs: digits and case changes scattered through it.
    let average_word = letters as f64 / words.len() as f64;
    if average_word < 3.0 {
        return true;
    }
    // More digits than a name carries.
    if digits * 3 >= letters_and_digits {
        return true;
    }
    // A long run of letters that cannot be said aloud.
    words.iter().any(|word| {
        let vowels = word
            .chars()
            .filter(|c| matches!(c.to_ascii_lowercase(), 'a' | 'e' | 'i' | 'o' | 'u' | 'y'))
            .count();
        word.len() >= 10 && vowels * 6 < word.len()
    })
}

fn is_stable_path_segment(seg: &str) -> bool {
    seg.len() >= 2
        && seg.len() <= 24
        && seg.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        && seg.chars().any(|c| c.is_ascii_lowercase())
        && seg.chars().filter(|c| c.is_ascii_digit()).count() * 2 < seg.len()
}

fn clean_label(label: &str) -> Result<String, RedactError> {
    let cleaned: String = label
        .chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .trim()
        .to_string();
    if cleaned.is_empty() {
        return Err(RedactError::InvalidScrubExample(
            "Give the rule a short name.".into(),
        ));
    }
    if cleaned.len() > MAX_LABEL_LEN {
        return Err(RedactError::InvalidScrubExample(
            "The rule name is too long.".into(),
        ));
    }
    Ok(cleaned)
}
