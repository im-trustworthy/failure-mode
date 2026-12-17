//! Images and other binary payloads are not stored.
//!
//! No rule reads encoded binary data and the secret rules cannot clean it, so a screenshot kept
//! in a run is kept unredacted. This pass runs before the secret rules and replaces each binary
//! payload with a short note that says what it was and how large it was
//! ([`fm_core::binary_note`]). Nothing else about the value changes: a content block keeps its
//! shape and its other fields, so everything that reads structure reads it as before.
//!
//! What counts as binary:
//!
//! 1. A payload field of a known envelope, when its value is base64 of at least
//!    [`MIN_PAYLOAD_CHARS`] characters:
//!    - `data` beside `"type": "base64"` (a `source` of an image or document block);
//!    - `data` beside `"type": "image" | "audio" | "video"`, or beside a media type field
//!      (`mimeType`, `media_type`, `mime_type`, `mediaType`): MCP content blocks, inline data;
//!    - `blob` beside `uri` or a media type field (an MCP resource);
//!    - `base64` (the file a coding agent read: an image, a PDF).
//! 2. A `data:<type>;base64,` URL anywhere in a string, unless the type is text.
//! 3. An unbroken run of at least [`MIN_BARE_RUN_CHARS`] base64 characters anywhere in a string,
//!    when the bytes it decodes to start with the signature of a known binary format.
//!
//! Everything else is left for the secret rules: ordinary long text, hex digests, tokens,
//! minified code, and base64 that does not start like a known binary format.

use fm_core::{binary_note, clean_media_type, RedactedRun, Span};
use serde_json::{Map, Value};

/// A payload field shorter than this is left alone: it is too small to be a file.
const MIN_PAYLOAD_CHARS: usize = 64;
/// A base64 run with no envelope around it must be at least this long to be looked at.
const MIN_BARE_RUN_CHARS: usize = 1024;
/// How many layers of JSON held in a string are opened.
const MAX_JSON_NESTING: u8 = 4;
/// A string longer than this is not parsed as JSON. The two string rules still run on it.
const MAX_JSON_TEXT_BYTES: usize = 32 * 1024 * 1024;

const MEDIA_TYPE_KEYS: &[&str] = &["mimeType", "media_type", "mime_type", "mediaType"];

/// What one pass replaced.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BinaryStats {
    /// Payloads replaced by a note.
    pub replaced: u32,
    /// Their size, in bytes, once decoded.
    pub bytes: u64,
}

impl BinaryStats {
    fn note(&mut self, media_type: Option<&str>, bytes: u64) -> String {
        self.replaced = self.replaced.saturating_add(1);
        self.bytes = self.bytes.saturating_add(bytes);
        binary_note(media_type, bytes)
    }
}

/// Replaces every binary payload in `value` with a note, in place.
pub fn strip_binary(value: &mut Value) -> BinaryStats {
    let mut stats = BinaryStats::default();
    strip_value(value, 0, &mut stats);
    stats
}

/// Replaces every binary payload in a piece of text with a note.
pub fn strip_binary_text(text: &mut String) -> BinaryStats {
    let mut stats = BinaryStats::default();
    if let Some(changed) = strip_text(text, 0, &mut stats) {
        *text = changed;
    }
    stats
}

/// Replaces every binary payload in the parts of a run that hold what an agent read or wrote.
pub(crate) fn strip_run_parts(
    spans: &mut [Span],
    final_output: &mut Value,
    attributes: &mut Map<String, Value>,
) -> BinaryStats {
    let mut stats = BinaryStats::default();
    for span in spans {
        if let Some(input) = span.input.as_mut() {
            strip_value(input, 0, &mut stats);
        }
        if let Some(output) = span.output.as_mut() {
            strip_value(output, 0, &mut stats);
        }
        strip_map(&mut span.attributes, 0, &mut stats);
        if let Some(error) = span.error.as_mut() {
            if let Some(changed) = strip_text(&error.message, 0, &mut stats) {
                error.message = changed;
            }
        }
    }
    strip_value(final_output, 0, &mut stats);
    strip_map(attributes, 0, &mut stats);
    stats
}

/// Replaces every binary payload in a run that is already stored, and adds what it replaced
/// to the run's record. Runs stored before binary data was left out still hold it; this is
/// applied before such a run leaves this computer for a hub.
pub fn strip_binary_from_run(run: &mut RedactedRun) -> BinaryStats {
    let stats = strip_run_parts(&mut run.spans, &mut run.final_output, &mut run.attributes);
    run.redaction_summary.binary_not_stored =
        run.redaction_summary.binary_not_stored.saturating_add(stats.replaced);
    run.redaction_summary.binary_bytes_not_stored =
        run.redaction_summary.binary_bytes_not_stored.saturating_add(stats.bytes);
    stats
}

pub(crate) fn strip_value(value: &mut Value, depth: u8, stats: &mut BinaryStats) {
    match value {
        Value::String(text) => {
            if let Some(changed) = strip_text(text, depth, stats) {
                *text = changed;
            }
        }
        Value::Array(items) => {
            for item in items {
                strip_value(item, depth, stats);
            }
        }
        Value::Object(map) => strip_map(map, depth, stats),
        Value::Null | Value::Bool(_) | Value::Number(_) => {}
    }
}

pub(crate) fn strip_map(map: &mut Map<String, Value>, depth: u8, stats: &mut BinaryStats) {
    for key in ["data", "blob", "base64"] {
        let Some(media_type) = payload_media_type(map, key) else {
            continue;
        };
        let Some(Value::String(payload)) = map.get(key) else {
            continue;
        };
        let Some(chars) = base64_chars(payload) else {
            continue;
        };
        if chars < MIN_PAYLOAD_CHARS {
            continue;
        }
        let media_type = media_type.or_else(|| sniff(payload.trim_start()).map(str::to_string));
        let note = stats.note(media_type.as_deref(), decoded_len(chars));
        map.insert(key.to_string(), Value::String(note));
    }
    for (_, value) in map.iter_mut() {
        strip_value(value, depth, stats);
    }
}

/// Decides whether `key` is the payload field of a known envelope. `None` means it is not.
/// `Some(None)` means it is, and the envelope does not say what the payload is.
fn payload_media_type(map: &Map<String, Value>, key: &str) -> Option<Option<String>> {
    if !map.get(key).is_some_and(Value::is_string) {
        return None;
    }
    let kind = map.get("type").and_then(Value::as_str);
    let stated = MEDIA_TYPE_KEYS
        .iter()
        .find_map(|name| map.get(*name).and_then(Value::as_str));
    let in_envelope = match key {
        "data" => {
            matches!(kind, Some("base64" | "image" | "audio" | "video")) || stated.is_some()
        }
        "blob" => map.contains_key("uri") || stated.is_some(),
        _ => true,
    };
    if !in_envelope {
        return None;
    }
    // The file a coding agent read names its media type in `type`.
    let media_type = stated
        .or_else(|| kind.filter(|kind| kind.contains('/')))
        .and_then(clean_media_type);
    Some(media_type)
}

/// The number of base64 characters in `text`, padding and line breaks left out. `None` when
/// anything in it is not base64.
fn base64_chars(text: &str) -> Option<usize> {
    let mut chars = 0usize;
    let mut padding = 0usize;
    for b in text.bytes() {
        match b {
            b'=' => padding += 1,
            b'\n' | b'\r' | b' ' | b'\t' => {}
            _ if is_base64_byte(b) && padding == 0 => chars += 1,
            _ => return None,
        }
    }
    (padding <= 2).then_some(chars)
}

fn is_base64_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'-' | b'_')
}

fn is_standard_base64_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/')
}

fn decoded_len(base64_chars: usize) -> u64 {
    (base64_chars as u64) * 3 / 4
}

/// Runs the string rules on `text`. Returns the new text when anything was replaced.
fn strip_text(text: &str, depth: u8, stats: &mut BinaryStats) -> Option<String> {
    if text.len() < MIN_PAYLOAD_CHARS {
        return None;
    }

    // A string that is a whole JSON document is opened, so the envelope rules apply inside it.
    let trimmed = text.trim();
    let looks_like_json = (trimmed.starts_with('{') && trimmed.ends_with('}'))
        || (trimmed.starts_with('[') && trimmed.ends_with(']'));
    if looks_like_json && depth < MAX_JSON_NESTING && trimmed.len() <= MAX_JSON_TEXT_BYTES {
        if let Ok(mut parsed) = serde_json::from_str::<Value>(trimmed) {
            let before = *stats;
            strip_value(&mut parsed, depth + 1, stats);
            if *stats == before {
                return None;
            }
            return serde_json::to_string(&parsed).ok();
        }
    }

    let without_urls = strip_data_urls(text, stats);
    let current = without_urls.as_deref().unwrap_or(text);
    strip_bare_runs(current, stats).or(without_urls)
}

/// Rule 2: `data:<type>;base64,<payload>`.
fn strip_data_urls(text: &str, stats: &mut BinaryStats) -> Option<String> {
    const MARK: &str = ";base64,";
    if !text.contains(MARK) {
        return None;
    }
    let bytes = text.as_bytes();
    let mut out: Option<String> = None;
    let mut last = 0usize;
    let mut from = 0usize;
    while let Some(offset) = text[from..].find(MARK) {
        let mark = from + offset;
        let payload_start = mark + MARK.len();
        from = payload_start;

        // Back from the mark to `data:`, over a media type and its parameters.
        let mut start = mark;
        while start > last && is_data_url_head_byte(bytes[start - 1]) {
            start -= 1;
        }
        let Some(head) = text[start..mark].rfind("data:").map(|at| start + at) else {
            continue;
        };
        let Some(media_type) = clean_media_type(&text[head + "data:".len()..mark]) else {
            continue;
        };
        if is_text_media_type(&media_type) {
            continue;
        }

        let mut end = payload_start;
        while end < bytes.len() && is_base64_byte(bytes[end]) {
            end += 1;
        }
        let chars = end - payload_start;
        if chars < MIN_PAYLOAD_CHARS {
            continue;
        }
        let mut padding = 0;
        while end < bytes.len() && bytes[end] == b'=' && padding < 2 {
            end += 1;
            padding += 1;
        }

        let buf = out.get_or_insert_with(|| String::with_capacity(text.len() / 4));
        buf.push_str(&text[last..head]);
        buf.push_str(&stats.note(Some(&media_type), decoded_len(chars)));
        last = end;
        from = end;
    }
    out.map(|mut buf| {
        buf.push_str(&text[last..]);
        buf
    })
}

fn is_data_url_head_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b':' | b'/' | b'.' | b'+' | b'-' | b';' | b'=' | b'_')
}

/// Types whose base64 form is text. The secret rules open those and read them.
fn is_text_media_type(media_type: &str) -> bool {
    media_type.starts_with("text/")
        || matches!(
            media_type,
            "application/json"
                | "application/xml"
                | "application/javascript"
                | "application/x-www-form-urlencoded"
                | "application/yaml"
                | "application/x-yaml"
        )
        || media_type.ends_with("+json")
}

/// Rule 3: a long unbroken base64 run that decodes to a known binary format.
fn strip_bare_runs(text: &str, stats: &mut BinaryStats) -> Option<String> {
    if text.len() < MIN_BARE_RUN_CHARS {
        return None;
    }
    let bytes = text.as_bytes();
    let mut out: Option<String> = None;
    let mut last = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        if !is_standard_base64_byte(bytes[i]) {
            i += 1;
            continue;
        }
        let start = i;
        while i < bytes.len() && is_standard_base64_byte(bytes[i]) {
            i += 1;
        }
        let chars = i - start;
        if chars < MIN_BARE_RUN_CHARS {
            continue;
        }
        let Some(media_type) = sniff(&text[start..i]) else {
            continue;
        };
        let mut end = i;
        let mut padding = 0;
        while end < bytes.len() && bytes[end] == b'=' && padding < 2 {
            end += 1;
            padding += 1;
        }
        let buf = out.get_or_insert_with(|| String::with_capacity(text.len() / 4));
        buf.push_str(&text[last..start]);
        buf.push_str(&stats.note(Some(media_type), decoded_len(chars)));
        last = end;
        i = end;
    }
    out.map(|mut buf| {
        buf.push_str(&text[last..]);
        buf
    })
}

/// Decodes the first bytes of a base64 text. Stops at the first character that is not base64.
fn decode_head(base64: &str) -> ([u8; 24], usize) {
    let mut out = [0u8; 24];
    let mut len = 0usize;
    let mut acc = 0u32;
    let mut bits = 0u32;
    for b in base64.bytes() {
        let sextet = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'\n' | b'\r' => continue,
            _ => break,
        };
        acc = (acc << 6) | u32::from(sextet);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out[len] = ((acc >> bits) & 0xff) as u8;
            len += 1;
            if len == out.len() {
                break;
            }
        }
    }
    (out, len)
}

/// The media type of the binary format `base64` starts like. `None` when it starts like none
/// of the formats listed here.
fn sniff(base64: &str) -> Option<&'static str> {
    let (buf, len) = decode_head(base64);
    let head = &buf[..len];
    let at = |offset: usize, magic: &[u8]| head.len() >= offset + magic.len() && &head[offset..offset + magic.len()] == magic;

    if at(0, b"\x89PNG\r\n\x1a\n") {
        return Some("image/png");
    }
    if at(0, b"\xff\xd8\xff") {
        return Some("image/jpeg");
    }
    if at(0, b"GIF87a") || at(0, b"GIF89a") {
        return Some("image/gif");
    }
    if at(0, b"RIFF") {
        if at(8, b"WEBP") {
            return Some("image/webp");
        }
        if at(8, b"WAVE") {
            return Some("audio/wav");
        }
        if at(8, b"AVI ") {
            return Some("video/x-msvideo");
        }
        return None;
    }
    if at(0, b"%PDF-") {
        return Some("application/pdf");
    }
    if at(0, b"PK\x03\x04") {
        return Some("application/zip");
    }
    if at(0, b"\x1f\x8b\x08") {
        return Some("application/gzip");
    }
    if at(0, b"II*\x00") || at(0, b"MM\x00*") {
        return Some("image/tiff");
    }
    if at(0, b"ID3") && head.len() >= 5 && (2..=4).contains(&head[3]) && head[4] == 0 {
        return Some("audio/mpeg");
    }
    if at(0, b"OggS\x00") {
        return Some("audio/ogg");
    }
    if at(0, b"fLaC\x00") {
        return Some("audio/flac");
    }
    if at(4, b"ftyp") {
        if at(8, b"avif") || at(8, b"avis") {
            return Some("image/avif");
        }
        if at(8, b"heic") || at(8, b"heix") || at(8, b"mif1") {
            return Some("image/heic");
        }
        return Some("video/mp4");
    }
    if at(0, b"\x1a\x45\xdf\xa3") {
        return Some("video/webm");
    }
    if at(0, b"wOFF\x00\x01\x00\x00") || at(0, b"wOFFOTTO") {
        return Some("font/woff");
    }
    if at(0, b"wOF2\x00\x01\x00\x00") || at(0, b"wOF2OTTO") {
        return Some("font/woff2");
    }
    if at(0, b"7z\xbc\xaf\x27\x1c") {
        return Some("application/x-7z-compressed");
    }
    if at(0, b"\xfd7zXZ\x00") {
        return Some("application/x-xz");
    }
    if at(0, b"BZh") && head.len() >= 10 && head[3].is_ascii_digit() && &head[4..10] == b"1AY&SY" {
        return Some("application/x-bzip2");
    }
    if at(0, b"\x7fELF") {
        return Some("application/x-elf");
    }
    if at(0, b"SQLite format 3\x00") {
        return Some("application/vnd.sqlite3");
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sniffs_formats_from_their_first_bytes() {
        assert_eq!(sniff("iVBORw0KGgoAAAANSUhEUgAAAAEAAAAB"), Some("image/png"));
        assert_eq!(sniff("/9j/4AAQSkZJRgABAQAAAQABAAD/2wBD"), Some("image/jpeg"));
        assert_eq!(sniff("R0lGODlhAQABAIAAAAAAAP///yH5BAEA"), Some("image/gif"));
        assert_eq!(sniff("JVBERi0xLjcKJeLjz9MKMSAwIG9iago8"), Some("application/pdf"));
        assert_eq!(sniff("UEsDBBQAAAAIAAAAIQAAAAAAAAAAAAAA"), Some("application/zip"));
        assert_eq!(sniff("UklGRiQAAABXRUJQVlA4IBgAAAAwAQCd"), Some("image/webp"));
        assert_eq!(sniff("UklGRiQAAABXQVZFZm10IBAAAAABAAEA"), Some("audio/wav"));
        assert_eq!(sniff("AAAAIGZ0eXBpc29tAAACAGlzb21pc28y"), Some("video/mp4"));
        // Text, a JSON object and random bytes are none of them.
        assert_eq!(sniff("VGhlIHF1aWNrIGJyb3duIGZveCBqdW1wcyBvdmVy"), None);
        assert_eq!(sniff("eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9"), None);
        assert_eq!(sniff("xVfKdLv/ZbZfiAugQcF1sayL00RQM02SaG6kSSiu"), None);
        assert_eq!(sniff(""), None);
    }

    #[test]
    fn counts_base64_characters_and_refuses_anything_else() {
        assert_eq!(base64_chars("QUJD"), Some(4));
        assert_eq!(base64_chars("QUJDRA=="), Some(6));
        assert_eq!(base64_chars("QUJD\nRUZH\r\n"), Some(8));
        assert_eq!(base64_chars("not base64!"), None);
        assert_eq!(base64_chars("QUJD=RUZH"), None);
        assert_eq!(base64_chars("QUJD==="), None);
    }
}
