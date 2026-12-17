//! Secrets that arrive wrapped: base64, hex, percent-encoding, or a JSON object in the middle of a
//! line of text. Each wrapper is opened once and the text inside goes through the same rules.
//!
//! Long base64 that is not text (images, archives, raw key bytes) is set aside while the other
//! rules run, so a wallet-key pattern can not fire on a stretch of image data.

use once_cell::sync::Lazy;
use regex::Regex;

use crate::names::{looks_secret, BLOB_CLOSE, BLOB_OPEN};

pub const PLACEHOLDER_ENCODED_SECRET: &str = "[REDACTED:ENCODED_SECRET]";
pub const CAT_ENCODED_SECRET: &str = "ENCODED_SECRET";

/// Base64 runs at least this long that do not decode to text are set aside untouched.
const BLOB_MIN_LEN: usize = 128;
const MAX_DECODE_LEN: usize = 512 * 1024;
const MAX_JSON_SPAN: usize = 256 * 1024;

static BASE64_RUN_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"[A-Za-z0-9+/_-]{20,}={0,2}").expect("valid base64 run pattern"));

static MEDIA_DATA_URI_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"data:(?:image|audio|video|font)/[A-Za-z0-9.+-]+;base64,[A-Za-z0-9+/=]+")
        .expect("valid data URI pattern")
});

static BLOB_MARK_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new("\u{E000}([0-9]+)\u{E001}").expect("valid blob mark pattern"));

static BASIC_PAIR_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^[^\s:]{1,64}:[^\s]{3,}$").expect("valid basic pair pattern"));

fn is_text_byte(b: u8) -> bool {
    (0x20..=0x7e).contains(&b) || b == b'\t' || b == b'\n' || b == b'\r'
}

fn sextet(b: u8) -> Option<u32> {
    match b {
        b'A'..=b'Z' => Some((b - b'A') as u32),
        b'a'..=b'z' => Some((b - b'a') as u32 + 26),
        b'0'..=b'9' => Some((b - b'0') as u32 + 52),
        b'+' | b'-' => Some(62),
        b'/' | b'_' => Some(63),
        _ => None,
    }
}

/// Decodes standard or URL-safe base64 when the result is plain printable text.
pub fn decode_base64_text(run: &str) -> Option<String> {
    let body = run.trim_end_matches('=');
    let standard = body.contains('+') || body.contains('/');
    let url_safe = body.contains('-') || body.contains('_');
    if (standard && url_safe) || body.len() % 4 == 1 || body.len() < 8 || body.len() > MAX_DECODE_LEN {
        return None;
    }
    let mut out: Vec<u8> = Vec::with_capacity(body.len() * 3 / 4);
    let mut acc = 0u32;
    let mut bits = 0u32;
    for b in body.bytes() {
        acc = (acc << 6) | sextet(b)?;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            let byte = ((acc >> bits) & 0xff) as u8;
            if !is_text_byte(byte) {
                return None;
            }
            out.push(byte);
        }
    }
    String::from_utf8(out).ok()
}

/// Decodes an even-length hex run when the result is plain printable text.
pub fn decode_hex_text(run: &str) -> Option<String> {
    if run.len() & 1 == 1 || run.len() > MAX_DECODE_LEN {
        return None;
    }
    let bytes = run.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(run.len() / 2);
    for pair in bytes.chunks(2) {
        let hi = (pair[0] as char).to_digit(16)?;
        let lo = (pair[1] as char).to_digit(16)?;
        let byte = (hi * 16 + lo) as u8;
        if !is_text_byte(byte) {
            return None;
        }
        out.push(byte);
    }
    String::from_utf8(out).ok()
}

/// Decodes `%XX` escapes. Returns `None` when nothing changes or the bytes are not UTF-8.
pub fn percent_decode(run: &str) -> Option<String> {
    let bytes = run.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut changed = false;
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hi = (bytes[i + 1] as char).to_digit(16);
            let lo = (bytes[i + 2] as char).to_digit(16);
            if let (Some(hi), Some(lo)) = (hi, lo) {
                out.push((hi * 16 + lo) as u8);
                changed = true;
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    if !changed {
        return None;
    }
    String::from_utf8(out).ok()
}

fn is_run_delimiter(b: u8) -> bool {
    b.is_ascii_whitespace() || matches!(b, b'"' | b'\'' | b'<' | b'>' | b'`')
}

/// Finds each stretch of non-space text that holds a `%XX` escape, decodes it and hands it to
/// `inner`. When `inner` scrubs something, the decoded and scrubbed text replaces the stretch.
pub fn scrub_percent_runs(text: String, inner: &mut dyn FnMut(&str) -> Option<String>) -> String {
    if !text.contains('%') {
        return text;
    }
    let bytes = text.as_bytes();
    let mut out: Option<String> = None;
    let mut last = 0usize;
    let mut i = 0usize;
    while i + 2 < bytes.len() {
        let escape = bytes[i] == b'%' && bytes[i + 1].is_ascii_hexdigit() && bytes[i + 2].is_ascii_hexdigit();
        if !escape {
            i += 1;
            continue;
        }
        let mut start = i;
        while start > last && !is_run_delimiter(bytes[start - 1]) {
            start -= 1;
        }
        let mut end = i;
        while end < bytes.len() && !is_run_delimiter(bytes[end]) {
            end += 1;
        }
        if let Some(scrubbed) = percent_decode(&text[start..end]).and_then(|decoded| inner(&decoded)) {
            let buf = out.get_or_insert_with(|| String::with_capacity(text.len()));
            buf.push_str(&text[last..start]);
            buf.push_str(&scrubbed);
            last = end;
        }
        i = end;
    }
    match out {
        Some(mut buf) => {
            buf.push_str(&text[last..]);
            buf
        }
        None => text,
    }
}

/// Text set aside by [`scrub_encoded_runs`], to be put back by [`restore_blobs`].
#[derive(Default)]
pub struct Blobs {
    kept: Vec<String>,
}

impl Blobs {
    fn mark(&mut self, text: &str) -> String {
        self.kept.push(text.to_string());
        format!("{BLOB_OPEN}{}{BLOB_CLOSE}", self.kept.len() - 1)
    }
}

/// Opens base64 and hex runs. A run that decodes to text is handed to `inner`; when `inner`
/// scrubs something, or the decoded text is itself one random-looking token or a `user:password`
/// pair, the whole run is replaced. Long runs that are not text are set aside in `blobs`.
///
/// Returns the new text and the number of runs replaced.
pub fn scrub_encoded_runs(
    text: String,
    blobs: &mut Blobs,
    inner: &mut dyn FnMut(&str) -> bool,
) -> (String, u32) {
    let can_mark = !text.contains(BLOB_OPEN) && !text.contains(BLOB_CLOSE);
    let mut out: Option<String> = None;
    let mut last = 0usize;
    let mut hits = 0u32;
    let push = |out: &mut Option<String>, last: &mut usize, start: usize, end: usize, rep: &str| {
        let buf = out.get_or_insert_with(|| String::with_capacity(text.len()));
        buf.push_str(&text[*last..start]);
        buf.push_str(rep);
        *last = end;
    };
    let mut media: Vec<(usize, usize)> = Vec::new();
    if can_mark && text.contains(";base64,") {
        media = MEDIA_DATA_URI_RE.find_iter(&text).map(|m| (m.start(), m.end())).collect();
    }
    let mut media_idx = 0usize;
    for m in BASE64_RUN_RE.find_iter(&text) {
        while media_idx < media.len() && media[media_idx].1 <= m.start() {
            let (start, end) = media[media_idx];
            if start >= last {
                let mark = blobs.mark(&text[start..end]);
                push(&mut out, &mut last, start, end, &mark);
            }
            media_idx += 1;
        }
        if m.start() < last || (media_idx < media.len() && media[media_idx].0 <= m.start()) {
            continue;
        }
        let run = m.as_str();
        let body = run.trim_end_matches('=');
        let is_hex = body.len() >= 32 && body.bytes().all(|b| b.is_ascii_hexdigit());
        let decoded = if is_hex { decode_hex_text(body) } else { decode_base64_text(run) };
        let secret = match &decoded {
            Some(plain) if plain.len() >= 6 => {
                inner(plain) || looks_secret(plain, 16) || BASIC_PAIR_RE.is_match(plain)
            }
            _ => false,
        };
        if secret {
            push(&mut out, &mut last, m.start(), m.end(), PLACEHOLDER_ENCODED_SECRET);
            hits += 1;
        } else if can_mark && !is_hex && run.len() >= BLOB_MIN_LEN {
            let mark = blobs.mark(run);
            push(&mut out, &mut last, m.start(), m.end(), &mark);
        }
    }
    while media_idx < media.len() {
        let (start, end) = media[media_idx];
        if start >= last {
            let mark = blobs.mark(&text[start..end]);
            push(&mut out, &mut last, start, end, &mark);
        }
        media_idx += 1;
    }
    match out {
        Some(mut buf) => {
            buf.push_str(&text[last..]);
            (buf, hits)
        }
        None => (text, hits),
    }
}

/// Puts back every run that was set aside and is still marked in `text`.
pub fn restore_blobs(text: String, blobs: &Blobs) -> String {
    if blobs.kept.is_empty() || !text.contains(BLOB_OPEN) {
        return text;
    }
    BLOB_MARK_RE
        .replace_all(&text, |caps: &regex::Captures| {
            caps[1]
                .parse::<usize>()
                .ok()
                .and_then(|idx| blobs.kept.get(idx))
                .cloned()
                .unwrap_or_default()
        })
        .into_owned()
}

/// Finds the end of the JSON object that opens at `bytes[start] == b'{'`.
/// Returns the offset just past the closing brace.
pub fn json_object_end(bytes: &[u8], start: usize) -> Option<usize> {
    let limit = bytes.len().min(start + MAX_JSON_SPAN);
    let mut depth = 0usize;
    let mut in_string = false;
    let mut i = start;
    while i < limit {
        let b = bytes[i];
        if in_string {
            if b == b'\\' {
                i += 1;
            } else if b == b'"' {
                in_string = false;
            }
        } else if b == b'"' {
            in_string = true;
        } else if b == b'{' || b == b'[' {
            depth += 1;
        } else if b == b'}' || b == b']' {
            depth = depth.checked_sub(1)?;
            if depth == 0 {
                return (b == b'}').then_some(i + 1);
            }
        }
        i += 1;
    }
    None
}

/// Returns `true` when the `{` at `start` is followed by a quoted key, as a JSON object is.
pub fn opens_json_object(bytes: &[u8], start: usize) -> bool {
    let mut i = start + 1;
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    i < bytes.len() && bytes[i] == b'"'
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_only_printable_text() {
        assert_eq!(decode_base64_text("dXNlcjpodW50ZXIy").as_deref(), Some("user:hunter2"));
        assert_eq!(decode_base64_text("dXNlcjpodW50ZXIyIQ==").as_deref(), Some("user:hunter2!"));
        assert_eq!(decode_base64_text("iVBORw0KGgoAAAANSUhEUgAAAAEAAAAB"), None);
        assert_eq!(decode_hex_text("736b5f6c6976655f61626331").as_deref(), Some("sk_live_abc1"));
        assert_eq!(percent_decode("a%40example.com").as_deref(), Some("a@example.com"));
        assert_eq!(percent_decode("plain"), None);
        assert_eq!(percent_decode("bad%zz"), None);
    }

    #[test]
    fn finds_the_end_of_an_embedded_object() {
        let text = br#"x {"a": "}", "b": [1, {"c": 2}]} y"#;
        assert_eq!(json_object_end(text, 2), Some(32));
        assert!(opens_json_object(text, 2));
        assert_eq!(json_object_end(b"{\"a\": 1", 0), None);
    }
}
