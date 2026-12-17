//! BIP-39 English mnemonic seed phrase detection.

use once_cell::sync::Lazy;
use regex::Regex;
use sha2::{Digest, Sha256};

use crate::bip39_words::BIP39_ENGLISH;

/// Placeholder used when redacting BIP-39 seed phrases.
pub const PLACEHOLDER_SEED_PHRASE: &str = "[REDACTED:SEED_PHRASE]";

/// Minimum number of consecutive lowercase BIP-39 words considered a seed phrase.
const MIN_SEED_WORDS: usize = 12;

/// Well-known legacy mnemonic words (e.g. from the widely used Electrum / early BIP-39
/// test vector `witch collapse practice feed shame open despair creek road again ice least`)
/// that are not in the final 2048-word BIP-39 English table.
const EXTRA_LEGACY_MNEMONIC_WORDS: &[&str] = &["collapse", "least", "shame", "witch"];

/// Returns `true` if `word` is in the official 2048-word BIP-39 English wordlist.
///
/// Uses binary search over the statically sorted table (`O(log 2048)`).
#[inline]
pub fn is_bip39_word(word: &str) -> bool {
    if word.len() < 3 || word.len() > 8 {
        return false;
    }
    if !word.bytes().all(|b| b.is_ascii_lowercase()) {
        return false;
    }
    BIP39_ENGLISH.binary_search(&word).is_ok()
}

/// Returns `true` if `word` is an official BIP-39 word or a recognized legacy mnemonic word.
/// Letter case is ignored. Digits are not seed words.
#[inline]
fn is_seed_phrase_word(word: &str) -> bool {
    if word.len() < 3 || word.len() > 8 || !word.bytes().all(|b| b.is_ascii_alphabetic()) {
        return false;
    }
    let mut buf = [0u8; 8];
    for (slot, b) in buf.iter_mut().zip(word.bytes()) {
        *slot = b.to_ascii_lowercase();
    }
    let Ok(lower) = std::str::from_utf8(&buf[..word.len()]) else {
        return false;
    };
    is_bip39_word(lower) || EXTRA_LEGACY_MNEMONIC_WORDS.binary_search(&lower).is_ok()
}

/// Returns the complete official 2048-word BIP-39 English wordlist.
pub fn wordlist() -> &'static [&'static str] {
    BIP39_ENGLISH.as_slice()
}

static LABEL_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)seed|mnemonic|recovery|phrase|backup|wallet|secret").expect("valid label pattern")
});

const VALID_LENGTHS: [usize; 5] = [12, 15, 18, 21, 24];

/// How the text between two neighbouring words is written.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Gap {
    /// Spaces, line breaks and list numbers: the way a phrase is normally written down.
    Plain,
    /// Commas, hyphens, bullets, pipes or quotes: a phrase in a list or a table, or any other list.
    Listy,
    Break,
}

fn classify_gap(raw: &str) -> Gap {
    if raw.len() > 24 {
        return Gap::Break;
    }
    let gap = raw.replace("\\n", " ").replace("\\r", " ").replace("\\t", " ");
    let mut listy = false;
    let mut digits = 0usize;
    for (idx, c) in gap.chars().enumerate() {
        match c {
            ' ' | '\t' | '\r' | '\n' | '.' | ')' | '(' | '#' => {}
            '0'..='9' => digits += 1,
            ':' if idx > 0 => {}
            ',' | ';' | '|' | '"' | '\'' | '`' | '-' | '*' | '\u{2022}' | '[' | ']' | '>' | '+' | '/' | '_' => {
                listy = true
            }
            _ => return Gap::Break,
        }
    }
    if digits > 3 {
        return Gap::Break;
    }
    if listy {
        Gap::Listy
    } else {
        Gap::Plain
    }
}

/// Returns `true` when `words` (lowercase) form a BIP-39 mnemonic with a correct checksum.
pub fn has_valid_checksum(words: &[String]) -> bool {
    if !VALID_LENGTHS.contains(&words.len()) {
        return false;
    }
    let mut bits: Vec<bool> = Vec::with_capacity(words.len() * 11);
    for word in words {
        let Ok(index) = BIP39_ENGLISH.binary_search(&word.as_str()) else {
            return false;
        };
        for shift in (0..11).rev() {
            bits.push((index >> shift) & 1 == 1);
        }
    }
    let checksum_bits = words.len() / 3;
    let entropy_bits = bits.len() - checksum_bits;
    let mut entropy = vec![0u8; entropy_bits / 8];
    for (idx, bit) in bits[..entropy_bits].iter().enumerate() {
        if *bit {
            entropy[idx / 8] |= 1 << (7 - idx % 8);
        }
    }
    let digest = Sha256::digest(&entropy);
    (0..checksum_bits).all(|idx| ((digest[idx / 8] >> (7 - idx % 8)) & 1 == 1) == bits[entropy_bits + idx])
}

/// Decides whether a list of single words (a JSON array, or a numbered JSON object) is a seed phrase.
pub fn word_list_is_seed_phrase(words: &[String], labelled: bool) -> bool {
    if words.len() < MIN_SEED_WORDS || !words.iter().all(|w| is_seed_phrase_word(w)) {
        return false;
    }
    let lower: Vec<String> = words.iter().map(|w| w.to_ascii_lowercase()).collect();
    labelled || has_valid_checksum(&lower)
}

/// Returns `true` when a field name says its value is a seed phrase.
pub fn is_seed_label(name: &str) -> bool {
    LABEL_RE.is_match(name)
}

struct Run {
    /// Byte range and the kind of gap before each word.
    words: Vec<(usize, usize, Gap)>,
    listy: bool,
}

fn flush(input: &str, run: &mut Option<Run>, spans: &mut Vec<(usize, usize)>) {
    let Some(run) = run.take() else {
        return;
    };
    let count = run.words.len();
    if count < MIN_SEED_WORDS {
        return;
    }
    let (start, end) = (run.words[0].0, run.words[count - 1].1);
    let mut whole = !run.listy;
    if !whole {
        let lower: Vec<String> =
            run.words.iter().map(|&(from, to, _)| input[from..to].to_ascii_lowercase()).collect();
        whole = has_valid_checksum(&lower);
    }
    if !whole {
        let mut from = start.saturating_sub(60);
        while !input.is_char_boundary(from) {
            from -= 1;
        }
        whole = LABEL_RE.is_match(&input[from..start]);
    }
    if whole {
        spans.push((start, end));
        return;
    }
    // A stray list word next to a phrase: keep looking at each stretch written with plain gaps.
    let mut first = 0usize;
    for idx in 1..=count {
        if idx == count || run.words[idx].2 == Gap::Listy {
            if idx - first >= MIN_SEED_WORDS {
                spans.push((run.words[first].0, run.words[idx - 1].1));
            }
            first = idx;
        }
    }
}

/// Scans `input` for BIP-39 seed phrases and replaces each with `[REDACTED:SEED_PHRASE]`.
///
/// Twelve or more words in a row separated by spaces, line breaks or list numbers are always
/// scrubbed. Words separated by commas, hyphens, bullets, pipes or quotes are scrubbed when they
/// form a mnemonic with a correct checksum, or when a label such as "seed" or "recovery" sits
/// just before them, so an ordinary list of common nouns is left alone.
///
/// Returns `(scrubbed_string, phrases_redacted)`.
pub fn redact_bip39_phrases(input: &str) -> (String, u32) {
    let bytes = input.as_bytes();
    let mut spans: Vec<(usize, usize)> = Vec::new();
    let mut run: Option<Run> = None;
    let mut prev_end = 0usize;
    let mut i = 0usize;

    while i < bytes.len() {
        // A written-out `\n`, `\r` or `\t` is a gap, not the first letter of the next word.
        if bytes[i] == b'\\' && i + 1 < bytes.len() && matches!(bytes[i + 1], b'n' | b'r' | b't') {
            i += 2;
            continue;
        }
        if !bytes[i].is_ascii_alphabetic() {
            i += 1;
            continue;
        }
        let start = i;
        while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
            i += 1;
        }
        let token = &input[start..i];
        let is_word = is_seed_phrase_word(token);
        let gap = match &run {
            Some(_) => classify_gap(&input[prev_end..start]),
            None => Gap::Break,
        };
        if !is_word || gap == Gap::Break {
            flush(input, &mut run, &mut spans);
        }
        if is_word {
            let current = run.get_or_insert_with(|| Run {
                words: Vec::new(),
                listy: false,
            });
            if gap == Gap::Listy {
                current.listy = true;
            }
            current.words.push((start, i, gap));
        }
        prev_end = i;
    }
    flush(input, &mut run, &mut spans);

    if spans.is_empty() {
        return (input.to_string(), 0);
    }

    let mut out = String::with_capacity(input.len());
    let mut cursor = 0usize;
    for &(start, end) in &spans {
        out.push_str(&input[cursor..start]);
        out.push_str(PLACEHOLDER_SEED_PHRASE);
        cursor = end;
    }
    out.push_str(&input[cursor..]);

    (out, spans.len() as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wordlist_is_complete_and_sorted() {
        let list = wordlist();
        assert_eq!(list.len(), 2048);
        for pair in list.windows(2) {
            assert!(pair[0] < pair[1], "wordlist out of order: {:?} >= {:?}", pair[0], pair[1]);
        }
        assert!(is_bip39_word("abandon"));
        assert!(is_bip39_word("zoo"));
        assert!(is_bip39_word("witness"));
        assert!(!is_bip39_word("the"));
        assert!(!is_bip39_word("and"));
        assert!(!is_bip39_word("Abandon"));
    }

    #[test]
    fn redacts_capitalized_and_numbered_phrases() {
        let phrase = "Abandon Ability Able About Above Absent Absorb Abstract Absurd Abuse Access Accident";
        let (out, count) = redact_bip39_phrases(phrase);
        assert_eq!(out, PLACEHOLDER_SEED_PHRASE);
        assert_eq!(count, 1);

        let numbered = "1. abandon 2. ability 3. able 4. about 5. above 6. absent 7. absorb 8. abstract 9. absurd 10. abuse 11. access 12. accident";
        let (out, count) = redact_bip39_phrases(numbered);
        assert_eq!(count, 1);
        assert!(!out.contains("abandon"), "{out}");
    }

    #[test]
    fn redacts_standard_mnemonic_lengths() {
        let phrase12 = "abandon ability able about above absent absorb abstract absurd abuse access accident";
        let (out, count) = redact_bip39_phrases(phrase12);
        assert_eq!(out, PLACEHOLDER_SEED_PHRASE);
        assert_eq!(count, 1);

        let phrase24 = "zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo wrong";
        let (out, count) = redact_bip39_phrases(phrase24);
        assert_eq!(out, PLACEHOLDER_SEED_PHRASE);
        assert_eq!(count, 1);

        let legacy12 = "witch collapse practice feed shame open despair creek road again ice least";
        let (out, count) = redact_bip39_phrases(legacy12);
        assert_eq!(out, PLACEHOLDER_SEED_PHRASE);
        assert_eq!(count, 1);
    }

    #[test]
    fn ignores_short_runs_and_normal_english() {
        let short11 = "abandon ability able about above absent absorb abstract absurd abuse access";
        let (out, count) = redact_bip39_phrases(short11);
        assert_eq!(out, short11);
        assert_eq!(count, 0);

        let prose = "The agent completed the workflow and returned 42 results from the api endpoint.";
        let (out, count) = redact_bip39_phrases(prose);
        assert_eq!(out, prose);
        assert_eq!(count, 0);
    }

    #[test]
    fn list_forms_need_a_checksum_or_a_label() {
        let valid = "legal winner thank year wave sausage worth useful legal winner thank yellow";
        for sep in [", ", ",", "-", " | ", "\n- ", "\", \""] {
            let text = valid.replace(' ', sep);
            let (out, count) = redact_bip39_phrases(&text);
            assert_eq!(count, 1, "{text}");
            assert!(!out.contains("winner"), "{out}");
        }
        let food = "in stock: pepper, lemon, olive, tomato, pumpkin, cherry, banana, orange, apple, garlic, walnut, onion, mango";
        let (out, count) = redact_bip39_phrases(food);
        assert_eq!(count, 0);
        assert_eq!(out, food);
        let stray = "[id add] #1 legal #2 winner #3 thank #4 year #5 wave #6 sausage #7 worth #8 useful #9 legal #10 winner #11 thank #12 yellow";
        let (out, count) = redact_bip39_phrases(stray);
        assert_eq!(count, 1);
        assert_eq!(out, "[id add] #1 [REDACTED:SEED_PHRASE]");
        let labelled = "wallet backup words: zoo, zoo, zoo, zoo, zoo, zoo, zoo, zoo, zoo, zoo, zoo, zoo";
        assert_eq!(redact_bip39_phrases(labelled).1, 1);
    }

    #[test]
    fn checksum_matches_the_reference_vectors() {
        let ok = |s: &str| has_valid_checksum(&s.split(' ').map(str::to_string).collect::<Vec<_>>());
        assert!(ok("abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about"));
        assert!(ok("legal winner thank year wave sausage worth useful legal winner thank yellow"));
        assert!(ok("zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo vote"));
        assert!(!ok("abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon"));
    }
}
