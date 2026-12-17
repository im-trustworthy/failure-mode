//! The notes FailureMode leaves where it did not store something.
//!
//! FailureMode keeps text only. An image, a PDF or any other binary payload is replaced at
//! capture by a short note that says what it was and how large it was. A run that is still
//! too large to send has its largest results replaced by a note of the same kind.
//!
//! A note is one line of text in a fixed form, so it can sit anywhere the payload sat: as the
//! value of a field, or in the middle of a longer string. Every view can show it as it is.
//!
//! ```text
//! [Not stored: image, image/png, 48213 bytes]
//! [Not stored: binary data, 48213 bytes]
//! [Not stored: result too large to keep, 9120443 bytes of text]
//! ```

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The size a finished run may have when it is sent, kept for later or stored.
///
/// The server refuses a request larger than 16 MiB. Half of that leaves room for the report
/// that travels with a run when it is synced to a hub.
pub const RUN_SIZE_BUDGET_BYTES: usize = 8 * 1024 * 1024;

/// The size a run is cut to when a server still answers "too large" to one within
/// [`RUN_SIZE_BUDGET_BYTES`]. That answer comes from something in front of the server, and
/// the usual limit there is 1 MB.
pub const RUN_SIZE_HARD_BUDGET_BYTES: usize = 900 * 1024;

/// Run attribute set when results were left out to make the run fit. Its value is a
/// [`ShortenedRun`].
pub const RUN_SHORTENED_ATTR: &str = "failuremode.shortened";

const NOTE_OPEN: &str = "[Not stored: ";
const RESULT_TOO_LARGE: &str = "result too large to keep";
const INPUT_TOO_LARGE: &str = "input too large to keep";

/// What was left out of a run to make it fit, as recorded under [`RUN_SHORTENED_ATTR`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShortenedRun {
    /// Tool results, tool inputs and final answers replaced by a note.
    #[serde(default)]
    pub results_not_stored: u32,
    /// The text those held, in bytes.
    #[serde(default)]
    pub bytes_not_stored: u64,
}

impl ShortenedRun {
    /// Reads the mark from a run's attributes. `None` when the run was not shortened.
    pub fn of(attributes: &serde_json::Map<String, Value>) -> Option<Self> {
        let mark: Self = serde_json::from_value(attributes.get(RUN_SHORTENED_ATTR)?.clone()).ok()?;
        (mark.results_not_stored > 0).then_some(mark)
    }

    /// One plain sentence for a report.
    pub fn plain_sentence(&self) -> String {
        let (results, were) = if self.results_not_stored == 1 {
            ("1 result".to_string(), "was")
        } else {
            (format!("{} results", self.results_not_stored), "were")
        };
        format!(
            "This run was shortened: {results} ({} of text) {were} too large to keep.",
            plain_size(self.bytes_not_stored)
        )
    }
}

/// What kind of thing a media type names, in one or two plain words.
pub fn binary_kind(media_type: Option<&str>) -> &'static str {
    let Some(media_type) = media_type else {
        return "binary data";
    };
    let lower = media_type.to_ascii_lowercase();
    match lower.split('/').next().unwrap_or("") {
        "image" => "image",
        "audio" => "audio",
        "video" => "video",
        "font" => "font",
        _ if lower == "application/pdf" => "PDF",
        _ => "file",
    }
}

/// Keeps a media type only when it is a plain `type/subtype`, so a note never carries
/// anything else a sender put in that field.
pub fn clean_media_type(raw: &str) -> Option<String> {
    let media_type = raw.split(';').next().unwrap_or("").trim();
    let plain = media_type.len() <= 80
        && media_type.split('/').count() == 2
        && media_type.split('/').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'+' | b'-'))
        });
    plain.then(|| media_type.to_ascii_lowercase())
}

/// The note left in place of an image or other binary payload of `bytes` bytes.
pub fn binary_note(media_type: Option<&str>, bytes: u64) -> String {
    let kind = binary_kind(media_type);
    match media_type {
        Some(media_type) => format!("{NOTE_OPEN}{kind}, {media_type}, {bytes} bytes]"),
        None => format!("{NOTE_OPEN}{kind}, {bytes} bytes]"),
    }
}

/// The note left in place of a tool result (or, with `input`, a tool input) that was too
/// large to keep.
pub fn too_large_note(input: bool, bytes: u64) -> String {
    let what = if input { INPUT_TOO_LARGE } else { RESULT_TOO_LARGE };
    format!("{NOTE_OPEN}{what}, {bytes} bytes of text]")
}

/// The size a [`too_large_note`] records, when `value` is exactly such a note.
pub fn too_large_note_bytes(value: &Value) -> Option<u64> {
    let rest = value.as_str()?.strip_prefix(NOTE_OPEN)?;
    let rest = rest
        .strip_prefix(RESULT_TOO_LARGE)
        .or_else(|| rest.strip_prefix(INPUT_TOO_LARGE))?;
    rest.strip_prefix(", ")?
        .strip_suffix(" bytes of text]")?
        .parse()
        .ok()
}

/// True when `value` is a note left in place of a result that was too large to keep.
pub fn is_too_large_note(value: &Value) -> bool {
    too_large_note_bytes(value).is_some()
}

/// A size in the words a person uses: `812 bytes`, `48 KB`, `1.2 MB`.
pub fn plain_size(bytes: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = 1024 * 1024;
    if bytes < KB {
        format!("{bytes} bytes")
    } else if bytes < MB {
        format!("{} KB", (bytes + KB / 2) / KB)
    } else {
        format!("{:.1} MB", bytes as f64 / MB as f64)
    }
}

/// Turns every note in `text` into a sentence: `Image, PNG, 47 KB. Not stored:
/// FailureMode keeps text only.` Text with no note comes back as it is.
pub fn notes_in_plain_words(text: &str) -> String {
    if !text.contains(NOTE_OPEN) {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find(NOTE_OPEN) {
        out.push_str(&rest[..at]);
        let after = &rest[at + NOTE_OPEN.len()..];
        match after.find(']').and_then(|end| plain_note(&after[..end]).map(|plain| (end, plain))) {
            Some((end, plain)) => {
                out.push_str(&plain);
                rest = &after[end + 1..];
            }
            None => {
                out.push_str(NOTE_OPEN);
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// The inside of one note, in plain words. `None` when it is not in the form written here.
fn plain_note(inside: &str) -> Option<String> {
    let parts: Vec<&str> = inside.split(", ").collect();
    let (what, size) = match parts.as_slice() {
        [what, size] => (what.to_string(), *size),
        [what, media_type, size] => match plain_format(media_type) {
            Some(format) if !what.eq_ignore_ascii_case(&format) => (format!("{what}, {format}"), *size),
            _ => (what.to_string(), *size),
        },
        _ => return None,
    };
    if let Some(bytes) = size.strip_suffix(" bytes of text") {
        let bytes: u64 = bytes.parse().ok()?;
        let what = capitalised(&what);
        return Some(format!("{what}: {} of text. Not stored.", plain_size(bytes)));
    }
    let bytes: u64 = size.strip_suffix(" bytes")?.parse().ok()?;
    Some(format!(
        "{}, {}. Not stored: FailureMode keeps text only.",
        capitalised(&what),
        plain_size(bytes)
    ))
}

/// The short name people use for a media type: `PNG` for `image/png`, `SVG` for
/// `image/svg+xml`.
fn plain_format(media_type: &str) -> Option<String> {
    let subtype = media_type.split('/').nth(1)?.split('+').next()?;
    let subtype = subtype.strip_prefix("x-").unwrap_or(subtype);
    (!subtype.is_empty()).then(|| subtype.to_ascii_uppercase())
}

fn capitalised(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn notes_are_written_and_read_back() {
        assert_eq!(
            binary_note(Some("image/png"), 48213),
            "[Not stored: image, image/png, 48213 bytes]"
        );
        assert_eq!(binary_note(None, 12), "[Not stored: binary data, 12 bytes]");
        assert_eq!(binary_note(Some("application/pdf"), 9), "[Not stored: PDF, application/pdf, 9 bytes]");
        assert_eq!(binary_note(Some("application/zip"), 9), "[Not stored: file, application/zip, 9 bytes]");

        let note = too_large_note(false, 9_120_443);
        assert_eq!(note, "[Not stored: result too large to keep, 9120443 bytes of text]");
        assert_eq!(too_large_note_bytes(&json!(note)), Some(9_120_443));
        assert!(is_too_large_note(&json!(too_large_note(true, 5))));
        assert!(!is_too_large_note(&json!(binary_note(Some("image/png"), 5))));
        assert!(!is_too_large_note(&json!({ "text": note })));
        assert!(!is_too_large_note(&json!("the result was too large to keep")));
    }

    #[test]
    fn a_media_type_is_kept_only_in_its_plain_form() {
        assert_eq!(clean_media_type("image/PNG").as_deref(), Some("image/png"));
        assert_eq!(clean_media_type("text/html; charset=utf-8").as_deref(), Some("text/html"));
        assert_eq!(clean_media_type("image/svg+xml").as_deref(), Some("image/svg+xml"));
        assert_eq!(clean_media_type("image"), None);
        assert_eq!(clean_media_type("image/png, and a secret"), None);
        assert_eq!(clean_media_type("a/b/c"), None);
    }

    #[test]
    fn notes_read_as_sentences() {
        assert_eq!(
            notes_in_plain_words("[Not stored: image, image/png, 1258291 bytes]"),
            "Image, PNG, 1.2 MB. Not stored: FailureMode keeps text only."
        );
        assert_eq!(
            notes_in_plain_words("[Not stored: PDF, application/pdf, 300000 bytes]"),
            "PDF, 293 KB. Not stored: FailureMode keeps text only."
        );
        assert_eq!(
            notes_in_plain_words("[Not stored: image, image/svg+xml, 10 bytes]"),
            "Image, SVG, 10 bytes. Not stored: FailureMode keeps text only."
        );
        assert_eq!(
            notes_in_plain_words("before [Not stored: binary data, 2048 bytes] after"),
            "before Binary data, 2 KB. Not stored: FailureMode keeps text only. after"
        );
        assert_eq!(
            notes_in_plain_words("[Not stored: result too large to keep, 9120443 bytes of text]"),
            "Result too large to keep: 8.7 MB of text. Not stored."
        );
        // Anything that is not one of the notes written here is left alone.
        assert_eq!(notes_in_plain_words("[Not stored: something else]"), "[Not stored: something else]");
        assert_eq!(notes_in_plain_words("[Not stored: open"), "[Not stored: open");
        assert_eq!(notes_in_plain_words("plain text"), "plain text");
    }

    #[test]
    fn the_mark_on_a_shortened_run_reads_back() {
        let mut attributes = serde_json::Map::new();
        assert_eq!(ShortenedRun::of(&attributes), None);
        attributes.insert(
            RUN_SHORTENED_ATTR.to_string(),
            json!({ "results_not_stored": 2, "bytes_not_stored": 3 * 1024 * 1024 }),
        );
        let mark = ShortenedRun::of(&attributes).unwrap();
        assert_eq!(
            mark.plain_sentence(),
            "This run was shortened: 2 results (3.0 MB of text) were too large to keep."
        );
    }
}
