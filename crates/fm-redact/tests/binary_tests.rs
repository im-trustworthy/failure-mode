//! Images and other binary payloads are replaced by a note, and nothing else is.
//!
//! Each fixture below is a shape binary data really arrives in: the file a coding agent read,
//! model content blocks, MCP content envelopes, `data:` URLs inside text, and bare base64.

use fm_core::{RedactedRun, RunIdentity, Span, SpanKind, SpanStatus, UnredactedRun};
use fm_redact::{strip_binary, strip_binary_from_run, strip_binary_text, Redactor};
use serde_json::{json, Value};

const PNG_HEAD: &[u8] = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR";
const JPEG_HEAD: &[u8] = b"\xff\xd8\xff\xe0\x00\x10JFIF\x00";
const PDF_HEAD: &[u8] = b"%PDF-1.7\n%\xe2\xe3\xcf\xd3\n";
const WAV_HEAD: &[u8] = b"RIFF\x24\x00\x00\x00WAVEfmt ";

fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        out.push(ALPHABET[(b[0] >> 2) as usize] as char);
        out.push(ALPHABET[(((b[0] & 3) << 4) | (b[1] >> 4)) as usize] as char);
        if chunk.len() > 1 {
            out.push(ALPHABET[(((b[1] & 15) << 2) | (b[2] >> 6)) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(ALPHABET[(b[2] & 63) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

/// `len` bytes that start with `head` and go on with bytes that are not text.
fn file(head: &[u8], len: usize) -> Vec<u8> {
    let mut bytes = head.to_vec();
    let mut state = 0x2545_f491u32;
    while bytes.len() < len {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        bytes.push((state >> 8) as u8);
    }
    bytes.truncate(len);
    bytes
}

fn png(len: usize) -> String {
    base64(&file(PNG_HEAD, len))
}

fn note(media_type: &str, kind: &str, bytes: usize) -> String {
    format!("[Not stored: {kind}, {media_type}, {bytes} bytes]")
}

fn stripped(mut value: Value) -> (Value, u32, u64) {
    let stats = strip_binary(&mut value);
    (value, stats.replaced, stats.bytes)
}

fn kept(value: Value) {
    let (after, replaced, _) = stripped(value.clone());
    assert_eq!(replaced, 0, "something was replaced in {value}");
    assert_eq!(after, value);
}

// ---- Shapes that are replaced ---------------------------------------------------------------

#[test]
fn an_image_a_coding_agent_read_is_replaced() {
    let (after, replaced, bytes) = stripped(json!({
        "type": "image",
        "file": {
            "base64": png(3000),
            "type": "image/png",
            "originalSize": 3000,
            "dimensions": { "originalWidth": 640, "originalHeight": 480 }
        }
    }));
    assert_eq!((replaced, bytes), (1, 3000));
    assert_eq!(
        after,
        json!({
            "type": "image",
            "file": {
                "base64": note("image/png", "image", 3000),
                "type": "image/png",
                "originalSize": 3000,
                "dimensions": { "originalWidth": 640, "originalHeight": 480 }
            }
        })
    );
}

#[test]
fn a_pdf_a_coding_agent_read_is_replaced_and_named_from_its_first_bytes() {
    let (after, replaced, _) = stripped(json!({
        "type": "pdf",
        "file": { "filePath": "/work/report.pdf", "base64": base64(&file(PDF_HEAD, 9000)), "originalSize": 9000 }
    }));
    assert_eq!(replaced, 1);
    assert_eq!(after["file"]["base64"], json!(note("application/pdf", "PDF", 9000)));
    assert_eq!(after["file"]["filePath"], json!("/work/report.pdf"));
}

#[test]
fn model_content_blocks_with_a_base64_source_are_replaced() {
    let (after, replaced, bytes) = stripped(json!([
        { "type": "text", "text": "Here is the screenshot and the contract." },
        { "type": "image", "source": { "type": "base64", "media_type": "image/jpeg", "data": base64(&file(JPEG_HEAD, 4500)) } },
        { "type": "document", "source": { "type": "base64", "media_type": "application/pdf", "data": base64(&file(PDF_HEAD, 6000)) } }
    ]));
    assert_eq!((replaced, bytes), (2, 10500));
    assert_eq!(after[0]["text"], json!("Here is the screenshot and the contract."));
    assert_eq!(after[1]["type"], json!("image"));
    assert_eq!(after[1]["source"]["type"], json!("base64"));
    assert_eq!(after[1]["source"]["media_type"], json!("image/jpeg"));
    assert_eq!(after[1]["source"]["data"], json!(note("image/jpeg", "image", 4500)));
    assert_eq!(after[2]["source"]["data"], json!(note("application/pdf", "PDF", 6000)));
}

#[test]
fn mcp_image_audio_and_resource_blocks_are_replaced() {
    let (after, replaced, _) = stripped(json!({
        "content": [
            { "type": "text", "text": "[{\"id\": 1}, {\"id\": 2}]" },
            { "type": "image", "data": png(2000), "mimeType": "image/png" },
            { "type": "audio", "data": base64(&file(WAV_HEAD, 5000)), "mimeType": "audio/wav" },
            { "type": "resource", "resource": { "uri": "file:///work/archive.bin", "mimeType": "application/octet-stream", "blob": base64(&file(b"\x00\x01\x02", 7000)) } },
            { "type": "resource", "resource": { "uri": "file:///work/notes.txt", "mimeType": "text/plain", "text": "plain notes" } }
        ],
        "isError": false
    }));
    assert_eq!(replaced, 3);
    let blocks = after["content"].as_array().unwrap();
    assert_eq!(blocks.len(), 5);
    assert_eq!(blocks[0]["text"], json!("[{\"id\": 1}, {\"id\": 2}]"));
    assert_eq!(blocks[1], json!({ "type": "image", "data": note("image/png", "image", 2000), "mimeType": "image/png" }));
    assert_eq!(blocks[2]["data"], json!(note("audio/wav", "audio", 5000)));
    assert_eq!(blocks[3]["resource"]["blob"], json!(note("application/octet-stream", "file", 7000)));
    assert_eq!(blocks[3]["resource"]["uri"], json!("file:///work/archive.bin"));
    assert_eq!(blocks[4]["resource"]["text"], json!("plain notes"));
    assert_eq!(after["isError"], json!(false));
}

#[test]
fn an_image_block_with_no_media_type_is_named_from_its_first_bytes_or_not_at_all() {
    let (after, _, _) = stripped(json!({ "type": "image", "data": png(1500) }));
    assert_eq!(after["data"], json!(note("image/png", "image", 1500)));

    let (after, replaced, _) = stripped(json!({ "type": "image", "data": base64(&file(b"\x00\x01", 1500)) }));
    assert_eq!(replaced, 1);
    assert_eq!(after["data"], json!("[Not stored: binary data, 1500 bytes]"));
}

#[test]
fn inline_data_beside_a_media_type_is_replaced() {
    let (after, replaced, _) = stripped(json!({
        "parts": [{ "inlineData": { "mimeType": "image/png", "data": png(900) } }]
    }));
    assert_eq!(replaced, 1);
    assert_eq!(after["parts"][0]["inlineData"]["data"], json!(note("image/png", "image", 900)));
}

#[test]
fn data_urls_inside_text_are_replaced_and_the_text_around_them_stays() {
    let url = format!("data:image/png;base64,{}", png(1200));
    let mut text = format!("<p>Total: 14 rows</p><img src=\"{url}\"> and ![chart]({url}) end");
    let stats = strip_binary_text(&mut text);
    assert_eq!(stats.replaced, 2);
    assert_eq!(stats.bytes, 2400);
    let n = note("image/png", "image", 1200);
    assert_eq!(text, format!("<p>Total: 14 rows</p><img src=\"{n}\"> and ![chart]({n}) end"));

    // With parameters before `;base64,`, and under a field that is not an envelope.
    let (after, replaced, _) = stripped(json!({
        "type": "image_url",
        "image_url": { "url": format!("data:image/jpeg;name=shot.jpg;base64,{}", base64(&file(JPEG_HEAD, 2000))) }
    }));
    assert_eq!(replaced, 1);
    assert_eq!(after["image_url"]["url"], json!(note("image/jpeg", "image", 2000)));

    // A format with no known first bytes is still replaced: the URL says what it is.
    let mut text = format!("font: url(data:font/ttf;base64,{})", base64(&file(b"\x00\x01\x00\x00", 800)));
    assert_eq!(strip_binary_text(&mut text).replaced, 1);
    assert_eq!(text, format!("font: url({})", note("font/ttf", "font", 800)));
}

#[test]
fn a_long_bare_base64_run_that_starts_like_a_known_format_is_replaced() {
    let mut text = format!("The tool printed the file:\n{}\nand then exited.", png(4000));
    let stats = strip_binary_text(&mut text);
    assert_eq!((stats.replaced, stats.bytes), (1, 4000));
    assert_eq!(
        text,
        format!("The tool printed the file:\n{}\nand then exited.", note("image/png", "image", 4000))
    );

    // Under a field with no envelope around it.
    let (after, replaced, _) = stripped(json!({ "stdout": base64(&file(PDF_HEAD, 3000)), "exit_code": 0 }));
    assert_eq!(replaced, 1);
    assert_eq!(after, json!({ "stdout": note("application/pdf", "PDF", 3000), "exit_code": 0 }));
}

#[test]
fn binary_data_inside_json_held_in_a_string_is_replaced() {
    let inner = json!({
        "rows": [{ "id": 1 }, { "id": 2 }, { "id": 3 }],
        "screenshot": { "type": "image", "data": png(700), "mimeType": "image/png" }
    });
    let (after, replaced, _) = stripped(json!({
        "content": [{ "type": "text", "text": inner.to_string() }]
    }));
    assert_eq!(replaced, 1);
    let text = after["content"][0]["text"].as_str().unwrap();
    let reparsed: Value = serde_json::from_str(text).unwrap();
    assert_eq!(reparsed["rows"], inner["rows"]);
    assert_eq!(reparsed["screenshot"]["data"], json!(note("image/png", "image", 700)));
}

// ---- Things that must stay exactly as they are ----------------------------------------------

#[test]
fn ordinary_long_text_is_kept() {
    let prose = "The quarterly report covers revenue, churn and the three open renewals. ".repeat(400);
    kept(json!(prose));
    kept(json!({ "content": [{ "type": "text", "text": prose }] }));
    // A very long word made of letters only is a base64 run by its characters, and still text.
    kept(json!("Lopadotemachoselachogaleokranioleipsano".repeat(60)));
}

#[test]
fn digests_tokens_and_code_are_kept() {
    kept(json!("sha256:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08"));
    kept(json!("9f86d081884c7d65".repeat(128)));
    kept(json!({ "data": "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08" }));
    kept(json!(format!(
        "eyJhbGciOiJSUzI1NiIsInR5cCI6IkpXVCJ9.{}.{}",
        base64(br#"{"sub":"1234567890","name":"A made-up user","admin":false,"iat":1516239022}"#).trim_end_matches('='),
        "c2lnbmF0dXJl".repeat(20)
    )));
    let minified = "function a(b,c){return b.map(function(d){return d*c}).filter(Boolean)};".repeat(120);
    kept(json!(minified));
    kept(json!({ "type": "text", "file": { "filePath": "/work/app.min.js", "content": minified, "numLines": 1 } }));
}

#[test]
fn base64_that_does_not_start_like_a_known_format_is_kept() {
    // Encoded text. The secret rules open it and read it.
    let encoded_text = base64("A plain paragraph of notes about the migration plan. ".repeat(40).as_bytes());
    assert!(encoded_text.len() > 1024);
    kept(json!(encoded_text));
    kept(json!(format!("payload={encoded_text}")));
    // Bytes of no known format, with no envelope to say what they are.
    let unknown = base64(&file(b"\x00\x11\x22\x33", 4000));
    kept(json!(unknown));
    kept(json!({ "data": unknown }));
    kept(json!({ "data": unknown, "type": "text" }));
    kept(json!({ "blob": unknown }));
    kept(json!({ "id": 7, "payload": unknown }));
}

#[test]
fn short_payloads_and_text_data_urls_are_kept() {
    kept(json!("background: url(data:image/gif;base64,R0lGODlhAQABAAAAACw=)"));
    kept(json!({ "type": "image", "data": "aGVsbG8gd29ybGQ=", "mimeType": "image/png" }));
    kept(json!({ "base64": "aGVsbG8gd29ybGQ=" }));
    kept(json!(format!(
        "data:text/plain;base64,{}",
        base64("An ordinary paragraph that happens to be encoded. ".repeat(10).as_bytes())
    )));
    kept(json!(format!(
        "data:application/json;base64,{}",
        base64(br#"{"rows":[{"id":1},{"id":2}],"note":"an ordinary document that is long enough to count"}"#)
    )));
    // A PNG signature in a run that is too short to be a file worth the risk.
    kept(json!(png(300)));
    // Words around `;base64,` that are not a data URL.
    kept(json!(format!("charset=utf-8;base64,{}", base64(&file(b"\x00\x11", 300)))));
}

#[test]
fn a_field_named_like_a_payload_that_holds_text_is_kept() {
    kept(json!({ "type": "image", "data": "not base64 at all: a caption that is longer than sixty-four characters in total" }));
    kept(json!({ "uri": "file:///a.txt", "blob": "this blob field holds a sentence, with spaces, so it is not base64 data at all" }));
    kept(json!({ "data": [1, 2, 3], "mimeType": "image/png" }));
}

// ---- The whole scrub ------------------------------------------------------------------------

fn tool_span(id: &str, input: Value, output: Value) -> Span {
    Span {
        id: id.to_string(),
        parent_id: None,
        name: format!("tool.{id}"),
        kind: SpanKind::Tool,
        started_at: Default::default(),
        ended_at: Default::default(),
        status: SpanStatus::Ok,
        input: Some(input),
        output: Some(output),
        attributes: Default::default(),
        error: None,
    }
}

fn run_with(spans: Vec<Span>, final_output: Value) -> UnredactedRun {
    let mut run = UnredactedRun::new(RunIdentity::local("demo", "tester", "made-up-agent"));
    run.spans = spans;
    run.final_output = final_output;
    run
}

fn scrub(run: UnredactedRun) -> RedactedRun {
    Redactor::default_strict().scrub(run)
}

#[test]
fn a_scrubbed_run_holds_no_binary_data_and_counts_what_it_left_out() {
    let token = format!("ghp_{}", "a1B2c3D4e5F6g7H8i9J0k1L2m3N4o5P6q7R8");
    let image_block = json!({ "type": "image", "source": { "type": "base64", "media_type": "image/png", "data": png(50_000) } });
    let run = run_with(
        vec![
            tool_span("Read", json!({ "file_path": "/work/shot.png" }), json!([image_block])),
            tool_span(
                "fetch",
                json!({ "url": "https://api.example.com/items", "attachment": format!("data:application/pdf;base64,{}", base64(&file(PDF_HEAD, 20_000))) }),
                json!({ "items": [{ "id": 1 }, { "id": 2 }], "token": token }),
            ),
        ],
        json!(format!("Done. Chart: data:image/png;base64,{}", png(10_000))),
    );

    let scrubbed = scrub(run);
    let flat = serde_json::to_string(&scrubbed).unwrap();
    assert!(flat.len() < 4000, "the run still holds {} bytes", flat.len());
    assert!(!flat.contains("iVBORw0KGgo"));
    assert!(!flat.contains("JVBERi0"));

    assert_eq!(scrubbed.redaction_summary.binary_not_stored, 3);
    assert_eq!(scrubbed.redaction_summary.binary_bytes_not_stored, 80_000);
    assert_eq!(
        scrubbed.spans[0].output.as_ref().unwrap()[0]["source"]["data"],
        json!(note("image/png", "image", 50_000))
    );
    assert_eq!(scrubbed.spans[1].input.as_ref().unwrap()["attachment"], json!(note("application/pdf", "PDF", 20_000)));
    assert_eq!(scrubbed.spans[1].output.as_ref().unwrap()["items"], json!([{ "id": 1 }, { "id": 2 }]));
    assert_eq!(scrubbed.final_output, json!(format!("Done. Chart: {}", note("image/png", "image", 10_000))));

    // The secret beside the images is still found, and counted as it was before.
    assert!(!flat.contains(&token));
    assert_eq!(scrubbed.redaction_summary.secrets_scrubbed, 1);
}

#[test]
fn text_is_scrubbed_exactly_as_before_and_binary_counts_stay_at_zero() {
    let token = format!("ghp_{}", "a1B2c3D4e5F6g7H8i9J0k1L2m3N4o5P6q7R8");
    let output = json!({
        "rows": [{ "email": "ada@example.com", "note": "call back on 2026-01-14" }],
        "log": format!("Authorization: Bearer {token}\nsha256:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08"),
        "prose": "The quarterly report covers revenue and churn. ".repeat(50),
    });
    let redactor = Redactor::default_strict();
    let (expected_output, expected) = redactor.scrub_json(&output);

    let scrubbed = redactor.scrub(run_with(vec![tool_span("query", json!({ "q": "rows" }), output)], json!("Done.")));

    assert_eq!(scrubbed.spans[0].output.as_ref().unwrap(), &expected_output);
    assert_eq!(scrubbed.redaction_summary.secrets_scrubbed, expected.secrets_scrubbed);
    assert_eq!(scrubbed.redaction_summary.categories, expected.categories);
    assert_eq!(scrubbed.redaction_summary.binary_not_stored, 0);
    assert_eq!(scrubbed.redaction_summary.binary_bytes_not_stored, 0);
    // A run with nothing left out writes no binary counts at all.
    let summary = serde_json::to_value(&scrubbed.redaction_summary).unwrap();
    assert!(summary.get("binary_not_stored").is_none());
    assert!(summary.get("binary_bytes_not_stored").is_none());
}

#[test]
fn a_second_pass_changes_nothing_and_counts_nothing_twice() {
    let redactor = Redactor::default_strict();
    for size in [64usize, 999, 4096, 123_456, 9_876_543] {
        let once = redactor.scrub(run_with(
            vec![tool_span("shot", json!({}), json!({ "type": "image", "data": png(size), "mimeType": "image/png" }))],
            json!(format!("See data:image/png;base64,{}", png(size))),
        ));
        assert_eq!(once.redaction_summary.binary_not_stored, 2, "size {size}");
        assert_eq!(once.redaction_summary.secrets_scrubbed, 0, "a note was read as a secret at size {size}");

        let twice = redactor.rescrub(once.clone());
        assert_eq!(twice.spans, once.spans, "size {size}");
        assert_eq!(twice.final_output, once.final_output, "size {size}");
        assert_eq!(twice.redaction_summary.binary_not_stored, 2);
        assert_eq!(twice.redaction_summary.secrets_scrubbed, 0);
    }
}

#[test]
fn a_run_stored_with_binary_data_loses_it_on_the_way_to_a_hub() {
    // A stored run is built here by putting the payload back after the scrub, the way a run
    // stored by an earlier build still holds it.
    let mut stored = scrub(run_with(vec![tool_span("Read", json!({}), json!("placeholder"))], json!("Done.")));
    stored.spans[0].output = Some(json!({ "type": "image", "file": { "base64": png(30_000), "type": "image/png" } }));
    assert_eq!(stored.redaction_summary.binary_not_stored, 0);

    let stats = strip_binary_from_run(&mut stored);
    assert_eq!((stats.replaced, stats.bytes), (1, 30_000));
    assert_eq!(stored.redaction_summary.binary_not_stored, 1);
    assert_eq!(stored.redaction_summary.binary_bytes_not_stored, 30_000);
    assert!(serde_json::to_string(&stored).unwrap().len() < 2000);

    let rescrubbed = Redactor::with_stage("hub_ingress").rescrub(stored.clone());
    assert_eq!(rescrubbed.spans, stored.spans);
    assert_eq!(rescrubbed.redaction_summary.binary_not_stored, 1);
}
