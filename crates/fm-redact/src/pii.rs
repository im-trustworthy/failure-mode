//! Personal data: email addresses, US Social Security numbers, payment cards, IBANs, phone
//! numbers, street addresses and the account name inside a home-folder path.
//!
//! Phone numbers and addresses are only matched in forms that rarely mean anything else: a
//! labelled number, a `+` country code, a `tel:` link, a US number with its area code in brackets, a US street line that
//! ends in a state and ZIP code, a PO box. Everything else is left alone and listed as not covered.

use fm_core::RedactionSummary;
use once_cell::sync::Lazy;
use regex::Regex;

use crate::detectors::{
    is_valid_luhn, record_hit, CAT_CREDIT_CARD, CAT_EMAIL, CAT_SSN, PLACEHOLDER_CREDIT_CARD,
    PLACEHOLDER_EMAIL, PLACEHOLDER_SSN,
};
use crate::rules::{scan, Step};

pub const PLACEHOLDER_IBAN: &str = "[REDACTED:IBAN]";
pub const PLACEHOLDER_PHONE: &str = "[REDACTED:PHONE]";
pub const PLACEHOLDER_ADDRESS: &str = "[REDACTED:ADDRESS]";
pub const PLACEHOLDER_USER: &str = "[REDACTED:USER]";
pub const CAT_IBAN: &str = "IBAN";
pub const CAT_PHONE: &str = "PHONE";
pub const CAT_ADDRESS: &str = "ADDRESS";

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("valid built-in pattern")
}

fn group<'a>(caps: &'a regex::Captures, idx: usize) -> &'a str {
    caps.get(idx).map_or("", |m| m.as_str())
}

static EMAIL_RE: Lazy<Regex> = Lazy::new(|| {
    re(r"(^|[^A-Za-z0-9._%+-])([A-Za-z0-9._%+-]{1,64}@(?:[A-Za-z0-9-]{1,63}\.)+([A-Za-z]{2,24}))")
});

/// File extensions that look like a top-level domain in the name of a double-density image.
const FILE_EXTENSIONS: &[&str] = &[
    "png", "jpg", "jpeg", "gif", "svg", "webp", "ico", "css", "js", "ts", "tsx", "jsx", "json",
    "map", "md", "txt", "html", "yml", "yaml", "lock", "toml", "py", "rs", "go", "rb",
];

static SSN_RE: Lazy<Regex> =
    Lazy::new(|| re(r"(^|[^0-9A-Za-z-])([0-9]{3}-[0-9]{2}-[0-9]{4})($|[^0-9A-Za-z-])"));

static SSN_LABELLED_RE: Lazy<Regex> = Lazy::new(|| {
    re(concat!(
        r"(?i)((?:^|[^A-Za-z0-9])(?:ssn|ss#|social security(?: number| no\.?)?|itin|tax ?id)",
        r#"\\*["']?\s*(?:number|no\.?)?\s*[:=#]?\s*\\*["']?)([0-9]{3}[ .-]?[0-9]{2}[ .-]?[0-9]{4})($|[^0-9])"#,
    ))
});

static NOT_SSN_CONTEXT_RE: Lazy<Regex> = Lazy::new(|| {
    re(r"(?i)part|model|sku|order|serial|item|ref|isbn|ticket|case|invoice|tracking|catalog|p/n|no\.")
});

static CARD_RE: Lazy<Regex> = Lazy::new(|| {
    re(r"(^|[^0-9A-Za-z.+-])([0-9](?:(?:\r?\n|[ \t.-])?[0-9]){12,40})($|[^0-9A-Za-z])")
});

static DIGIT_GROUP_RE: Lazy<Regex> = Lazy::new(|| re(r"[0-9]+"));

static TRACK_RE: Lazy<Regex> = Lazy::new(|| re(r"(%B)([0-9]{13,19})(\^)"));

static IBAN_RE: Lazy<Regex> = Lazy::new(|| {
    re(r"(^|[^A-Za-z0-9])([A-Z]{2}[0-9]{2}(?: ?[A-Z0-9]{4}){2,7}(?: ?[A-Z0-9]{1,3})?)($|[^A-Za-z0-9])")
});

static PHONE_RES: Lazy<Vec<Regex>> = Lazy::new(|| {
    vec![
        re(r"((?:^|[^A-Za-z0-9])tel:)(\+?[0-9][0-9().-]{6,18}[0-9])"),
        re(r"(^|[^A-Za-z0-9+])(\+[1-9](?:[ .-]?\(?[0-9]\)?){7,14})"),
        re(r"(^|[^0-9A-Za-z])(\([2-9][0-9]{2}\) ?[0-9]{3}[-. ][0-9]{4})"),
        re(concat!(
            r"(?i)((?:^|[^A-Za-z0-9])(?:phone|mobile|mob|cell|tel|telephone|fax|whatsapp|contact number|call me at)",
            r#"\\*["']?\s*[.:=#]?\s*\\*["']?)(\+?[0-9(][0-9 ().-]{6,18}[0-9])"#,
        )),
    ]
});

static US_ADDRESS_RE: Lazy<Regex> = Lazy::new(|| {
    re(concat!(
        r"(^|[^A-Za-z0-9])([0-9]{1,6} [A-Z][A-Za-z']+(?: [A-Z][A-Za-z']+){0,3} ",
        r"(?:Street|St|Avenue|Ave|Road|Rd|Lane|Ln|Drive|Dr|Court|Ct|Boulevard|Blvd|Way|Place|Pl|Terrace|Ter",
        r"|Circle|Cir|Highway|Hwy|Parkway|Pkwy|Square|Sq|Trail|Trl)\.?",
        r"[^\r\n]{0,60}?[^A-Za-z0-9][A-Z]{2} [0-9]{5}(?:-[0-9]{4})?)",
    ))
});

static PO_BOX_RE: Lazy<Regex> = Lazy::new(|| {
    re(r"(^|[^A-Za-z0-9])(P\.?O\.? Box [0-9]{1,7}(?:, [A-Za-z .]{2,40}, [A-Z]{2} [0-9]{5}(?:-[0-9]{4})?)?)")
});

static HOME_PATH_RE: Lazy<Regex> = Lazy::new(|| {
    re(r#"((?:^|[^A-Za-z0-9._~%-])(?:/Users/|/home/|[A-Za-z]:(?:\\{1,2}|/)Users(?:\\{1,2}|/)))([^/\\\s"'<>:|*?]+)"#)
});

const SHARED_HOME_NAMES: &[&str] = &["Shared", "Public", "Default"];

fn digits_of(text: &str) -> Vec<u8> {
    text.bytes().filter(u8::is_ascii_digit).map(|b| b - b'0').collect()
}

/// Returns `true` when the leading digits and the length match a card network.
pub fn is_card_shape(digits: &[u8]) -> bool {
    let n = digits.len();
    if n < 12 {
        return false;
    }
    let prefix = |k: usize| digits[..k].iter().fold(0u32, |acc, d| acc * 10 + *d as u32);
    let (p1, p2, p3, p4) = (prefix(1), prefix(2), prefix(3), prefix(4));
    if p1 == 4 {
        return n == 13 || n == 16 || n == 19;
    }
    if (51..=55).contains(&p2) || (2221..=2720).contains(&p4) {
        return n == 16;
    }
    if p2 == 34 || p2 == 37 {
        return n == 15;
    }
    if p4 == 6011 || p2 == 65 || (644..=649).contains(&p3) || p2 == 62 || (3528..=3589).contains(&p4) {
        return (16..=19).contains(&n);
    }
    if (300..=305).contains(&p3) || p2 == 36 || p2 == 38 || p2 == 39 {
        return (14..=19).contains(&n);
    }
    if p2 == 50 || (56..=69).contains(&p2) {
        return (12..=19).contains(&n);
    }
    false
}

/// Returns `true` when the digits are a plausible card number: a known network and a valid check digit.
pub fn is_card_number(digits: &[u8]) -> bool {
    digits.len() >= 13 && is_card_shape(digits) && is_valid_luhn(digits)
}

fn separators_agree(text: &str) -> bool {
    let mut seen: Option<u8> = None;
    for b in text.bytes() {
        if b.is_ascii_digit() || b == b'\r' {
            continue;
        }
        match seen {
            None => seen = Some(b),
            Some(prev) if prev != b => return false,
            _ => {}
        }
    }
    true
}

/// Finds the card number inside a run of digit groups. Returns its byte range within `run`.
fn find_card(run: &str) -> Option<(usize, usize)> {
    let groups: Vec<(usize, usize)> = DIGIT_GROUP_RE.find_iter(run).map(|m| (m.start(), m.end())).collect();
    for first in 0..groups.len() {
        for last in (first..groups.len()).rev() {
            let (start, end) = (groups[first].0, groups[last].1);
            let span = &run[start..end];
            let digits = digits_of(span);
            if digits.len() > 19 {
                continue;
            }
            if digits.len() < 13 {
                break;
            }
            let bytes = run.as_bytes();
            let decimal = (start > 0 && bytes[start - 1] == b'.') || (end < bytes.len() && bytes[end] == b'.');
            if !decimal && separators_agree(span) && is_card_number(&digits) {
                return Some((start, end));
            }
        }
    }
    None
}

fn iban_is_valid(candidate: &str) -> bool {
    let compact: Vec<u8> = candidate.bytes().filter(|b| *b != b' ').collect();
    if compact.len() < 15 || compact.len() > 34 {
        return false;
    }
    let mut rem = 0u32;
    for b in compact[4..].iter().chain(compact[..4].iter()) {
        if b.is_ascii_digit() {
            rem = (rem * 10 + (*b - b'0') as u32) % 97;
        } else {
            rem = (rem * 100 + (*b - b'A') as u32 + 10) % 97;
        }
    }
    rem == 1
}

pub fn scrub_pii(mut text: String, summary: &mut RedactionSummary, digits: usize) -> String {
    if text.contains('@') {
        let (next, hits) = scan(text, &EMAIL_RE, |input, caps| {
            let address = group(caps, 2);
            let tld = group(caps, 3).to_ascii_lowercase();
            // `ssh://deploy@host.example.com` names a login on a host, not a mailbox.
            let in_url = caps.get(2).is_some_and(|m| input[..m.start()].ends_with("://"));
            if in_url || address.starts_with("git@") || FILE_EXTENSIONS.contains(&tld.as_str()) {
                return Step::Skip;
            }
            Step::Replace(format!("{}{PLACEHOLDER_EMAIL}", group(caps, 1)))
        });
        text = next;
        record_hit(summary, CAT_EMAIL, hits);
    }
    if digits < 7 {
        return text;
    }

    let mut ssn_hits = 0u32;
    if digits >= 9 {
        let (next, hits) = scan(text, &SSN_LABELLED_RE, |_, caps| {
            Step::Replace(format!("{}{PLACEHOLDER_SSN}{}", group(caps, 1), group(caps, 3)))
        });
        text = next;
        ssn_hits = hits;
    }
    if digits >= 9 && text.contains('-') {
        let (next, hits) = scan(text, &SSN_RE, |input, caps| {
            let number = group(caps, 2);
            let at = caps.get(2).map_or(0, |m| m.start());
            let mut from = at.saturating_sub(24);
            while !input.is_char_boundary(from) {
                from += 1;
            }
            let invalid = number.starts_with("000") || &number[4..6] == "00" || &number[7..] == "0000";
            if invalid || NOT_SSN_CONTEXT_RE.is_match(&input[from..at]) {
                return Step::Resume(at + 1);
            }
            Step::Replace(format!("{}{PLACEHOLDER_SSN}{}", group(caps, 1), group(caps, 3)))
        });
        text = next;
        ssn_hits += hits;
    }
    record_hit(summary, CAT_SSN, ssn_hits);

    if digits >= 12 {
        let (next, hits) = scan(text, &CARD_RE, |_, caps| {
            let run = group(caps, 2);
            match find_card(run) {
                Some((start, end)) => Step::Replace(format!(
                    "{}{}{PLACEHOLDER_CREDIT_CARD}{}{}",
                    group(caps, 1),
                    &run[..start],
                    &run[end..],
                    group(caps, 3)
                )),
                None => Step::Skip,
            }
        });
        text = next;
        let mut card_hits = hits;
        if text.contains("%B") {
            let (next, hits) = scan(text, &TRACK_RE, |_, caps| {
                if !is_card_number(&digits_of(group(caps, 2))) {
                    return Step::Skip;
                }
                Step::Replace(format!("%B{PLACEHOLDER_CREDIT_CARD}^"))
            });
            text = next;
            card_hits += hits;
        }
        record_hit(summary, CAT_CREDIT_CARD, card_hits);

        let (next, hits) = scan(text, &IBAN_RE, |_, caps| {
            let mut candidate = group(caps, 2);
            for _ in 0..3 {
                if iban_is_valid(candidate) {
                    let rest = &group(caps, 2)[candidate.len()..];
                    return Step::Replace(format!(
                        "{}{PLACEHOLDER_IBAN}{rest}{}",
                        group(caps, 1),
                        group(caps, 3)
                    ));
                }
                match candidate.rfind(' ') {
                    Some(cut) => candidate = &candidate[..cut],
                    None => break,
                }
            }
            Step::Skip
        });
        text = next;
        record_hit(summary, CAT_IBAN, hits);
    }

    let mut phone_hits = 0u32;
    let phone_guards = [text.contains("tel:"), text.contains('+'), text.contains('('), true];
    for (pattern, wanted) in PHONE_RES.iter().zip(phone_guards) {
        if !wanted {
            continue;
        }
        let (next, hits) = scan(text, pattern, |_, caps| {
            let number = group(caps, 2).trim_end_matches(['.', '-', ' ', '(']);
            let count = digits_of(number).len();
            if !(7..=15).contains(&count) {
                return Step::Skip;
            }
            Step::Replace(format!(
                "{}{PLACEHOLDER_PHONE}{}",
                group(caps, 1),
                &group(caps, 2)[number.len()..]
            ))
        });
        text = next;
        phone_hits += hits;
    }
    record_hit(summary, CAT_PHONE, phone_hits);

    let mut address_hits = 0u32;
    for pattern in [&*US_ADDRESS_RE, &*PO_BOX_RE] {
        if digits < 6 && !text.contains(" Box ") {
            break;
        }
        let (next, hits) = scan(text, pattern, |_, caps| {
            Step::Replace(format!("{}{PLACEHOLDER_ADDRESS}", group(caps, 1)))
        });
        text = next;
        address_hits += hits;
    }
    record_hit(summary, CAT_ADDRESS, address_hits);
    text
}

/// Replaces the account name in `/Users/<name>/`, `/home/<name>/` and `C:\Users\<name>\` paths.
/// The rest of the path stays readable. This is not counted as a scrubbed secret.
pub fn mask_home_paths(text: String) -> String {
    if !(text.contains("/Users/") || text.contains("/home/") || text.contains("Users\\")) {
        return text;
    }
    scan(text, &HOME_PATH_RE, |_, caps| {
        let name = group(caps, 2);
        if SHARED_HOME_NAMES.contains(&name) || name.starts_with("[REDACTED") || name.starts_with('$') {
            return Step::Skip;
        }
        Step::Replace(format!("{}{PLACEHOLDER_USER}", group(caps, 1)))
    })
    .0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn card_shape_follows_the_network_tables() {
        assert!(is_card_number(&digits_of("4242 4242 4242 4242")));
        assert!(is_card_number(&digits_of("378282246310005")));
        assert!(is_card_number(&digits_of("5555555555554444")));
        assert!(is_card_number(&digits_of("6011111111111117")));
        // A 15-digit IMEI passes the check digit but is not a card length for its prefix.
        assert!(!is_card_number(&digits_of("356938035643809")));
        assert!(!is_card_number(&digits_of("1790000000000000")));
    }

    #[test]
    fn iban_check_digits_are_verified() {
        assert!(iban_is_valid("DE89 3704 0044 0532 0130 00"));
        assert!(iban_is_valid("GB82WEST12345698765432"));
        assert!(!iban_is_valid("DE89 3704 0044 0532 0130 01"));
    }

    #[test]
    fn home_paths_keep_everything_but_the_account_name() {
        assert_eq!(mask_home_paths("/Users/you/work/app.rs".into()), "/Users/[REDACTED:USER]/work/app.rs");
        assert_eq!(mask_home_paths("cd /home/deploy && ls".into()), "cd /home/[REDACTED:USER] && ls");
        let single = ["C:", "Users", "you", "AppData"].join("\\");
        assert_eq!(mask_home_paths(single), ["C:", "Users", "[REDACTED:USER]", "AppData"].join("\\"));
        assert_eq!(mask_home_paths(r"C:\\Users\\you\\x".into()), r"C:\\Users\\[REDACTED:USER]\\x");
        assert_eq!(mask_home_paths("C:/Users/you/x".into()), "C:/Users/[REDACTED:USER]/x");
        assert_eq!(mask_home_paths("https://example.com/home/dashboard".into()), "https://example.com/home/dashboard");
        let shared = format!("/Users/{}/tools", "Shared");
        assert_eq!(mask_home_paths(shared.clone()), shared);
        let masked = "/Users/[REDACTED:USER]/x".to_string();
        assert_eq!(mask_home_paths(masked.clone()), masked);
    }
}
