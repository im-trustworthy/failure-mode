//! A run that is too large to send is shortened, not lost.
//!
//! This is the last resort, after binary data has already been left out. The largest tool
//! results are replaced by a note ([`fm_core::too_large_note`]), largest first, until the run
//! fits. Tool inputs follow, then the final answer. Every span stays, with its status, its
//! error, its counts and its attributes, and the run is marked ([`fm_core::RUN_SHORTENED_ATTR`])
//! so that everything that shows it can say it was shortened.

use fm_core::{too_large_note, RedactedRun, ShortenedRun, Span, RUN_SHORTENED_ATTR};
use serde::Serialize;
use serde_json::{Map, Value};

/// Room left for the parts of a run that are not measured here: its identity, its times and
/// the mark this pass adds.
const FIXED_PARTS_BYTES: usize = 16 * 1024;
/// A value smaller than this is never replaced. Replacing it would free next to nothing.
const SMALLEST_REPLACED_BYTES: usize = 1024;

/// Counts the bytes of a value written as JSON, without building the text.
fn json_len<T: Serialize + ?Sized>(value: &T) -> usize {
    struct Counter(usize);
    impl std::io::Write for Counter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0 += buf.len();
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut counter = Counter(0);
    let _ = serde_json::to_writer(&mut counter, value);
    counter.0
}

#[derive(Clone, Copy)]
enum Part {
    Output(usize),
    Input(usize),
    FinalOutput,
}

/// Shortens the parts of a run until they fit in `budget` bytes of JSON. Returns what was
/// left out by this call, or `None` when the run already fits.
///
/// A run made of many small values, or one whose bulk sits somewhere other than its results,
/// inputs and final answer, can still be over the budget afterwards. The caller sends it as
/// it is and the server decides.
pub fn shorten_parts_to_fit(
    spans: &mut [Span],
    final_output: &mut Value,
    attributes: &mut Map<String, Value>,
    budget: usize,
) -> Option<ShortenedRun> {
    let mut total = json_len(spans) + json_len(final_output) + json_len(attributes) + FIXED_PARTS_BYTES;
    if total <= budget {
        return None;
    }

    let large = |len: usize| len >= SMALLEST_REPLACED_BYTES;
    let mut outputs: Vec<(usize, Part)> = Vec::new();
    let mut inputs: Vec<(usize, Part)> = Vec::new();
    for (index, span) in spans.iter().enumerate() {
        if let Some(len) = span.output.as_ref().map(json_len).filter(|len| large(*len)) {
            outputs.push((len, Part::Output(index)));
        }
        if let Some(len) = span.input.as_ref().map(json_len).filter(|len| large(*len)) {
            inputs.push((len, Part::Input(index)));
        }
    }
    outputs.sort_by_key(|(len, _)| std::cmp::Reverse(*len));
    inputs.sort_by_key(|(len, _)| std::cmp::Reverse(*len));
    let mut order = outputs;
    order.append(&mut inputs);
    let final_len = json_len(final_output);
    if large(final_len) {
        order.push((final_len, Part::FinalOutput));
    }

    let mut left_out = ShortenedRun::default();
    for (len, part) in order {
        if total <= budget {
            break;
        }
        let slot = match part {
            Part::Output(index) => spans[index].output.get_or_insert(Value::Null),
            Part::Input(index) => spans[index].input.get_or_insert(Value::Null),
            Part::FinalOutput => &mut *final_output,
        };
        // The size a note gives is the size of the text itself, where the value is text.
        let text_bytes = slot.as_str().map_or(len, str::len) as u64;
        let note = Value::String(too_large_note(matches!(part, Part::Input(_)), text_bytes));
        total = total.saturating_sub(len).saturating_add(json_len(&note));
        *slot = note;
        left_out.results_not_stored += 1;
        left_out.bytes_not_stored += text_bytes;
    }
    if left_out.results_not_stored == 0 {
        return None;
    }

    // A run can be shortened twice: by its sender, and again when a server asks for less.
    let mut mark = ShortenedRun::of(attributes).unwrap_or_default();
    mark.results_not_stored += left_out.results_not_stored;
    mark.bytes_not_stored += left_out.bytes_not_stored;
    if let Ok(value) = serde_json::to_value(mark) {
        attributes.insert(RUN_SHORTENED_ATTR.to_string(), value);
    }
    Some(left_out)
}

/// [`shorten_parts_to_fit`] for a scrubbed run.
pub fn shorten_run_to_fit(run: &mut RedactedRun, budget: usize) -> Option<ShortenedRun> {
    shorten_parts_to_fit(&mut run.spans, &mut run.final_output, &mut run.attributes, budget)
}

#[cfg(test)]
mod tests {
    use super::*;
    use fm_core::{is_too_large_note, SpanError, SpanKind, SpanStatus};
    use serde_json::json;

    fn span(id: &str, input: Value, output: Value) -> Span {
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
            attributes: Map::new(),
            error: None,
        }
    }

    fn text(bytes: usize) -> Value {
        Value::String("lorem ipsum ".repeat(bytes / 12 + 1)[..bytes].to_string())
    }

    #[test]
    fn a_run_that_fits_is_not_touched() {
        let mut spans = vec![span("a", json!({"q": 1}), text(50_000))];
        let before = spans.clone();
        let mut final_output = json!("done");
        let mut attributes = Map::new();
        assert_eq!(
            shorten_parts_to_fit(&mut spans, &mut final_output, &mut attributes, 200_000),
            None
        );
        assert_eq!(spans, before);
        assert!(attributes.is_empty());
    }

    #[test]
    fn the_largest_results_go_first_and_everything_else_stays() {
        let mut failed = span("failed", json!({"q": "x"}), text(40_000));
        failed.status = SpanStatus::Error;
        failed.error = Some(SpanError {
            message: "HTTP 500".to_string(),
            code: None,
            http_status: Some(500),
        });
        failed.attributes.insert("pagination.has_more".to_string(), json!(true));
        let mut spans = vec![
            span("small", json!({"q": "x"}), text(2_000)),
            span("huge", json!({"q": "x"}), text(400_000)),
            failed,
            span("big", json!({"q": "x"}), text(300_000)),
        ];
        let mut final_output = json!("The answer.");
        let mut attributes = Map::new();

        let left_out =
            shorten_parts_to_fit(&mut spans, &mut final_output, &mut attributes, 300_000).unwrap();

        // The two largest were enough. The third largest and the small one were not touched.
        assert_eq!(left_out.results_not_stored, 2);
        assert!(left_out.bytes_not_stored >= 700_000);
        assert!(is_too_large_note(spans[1].output.as_ref().unwrap()));
        assert!(is_too_large_note(spans[3].output.as_ref().unwrap()));
        assert!(!is_too_large_note(spans[0].output.as_ref().unwrap()));
        assert!(!is_too_large_note(spans[2].output.as_ref().unwrap()));
        assert_eq!(final_output, json!("The answer."));

        // Status, error, attributes and inputs are all still there.
        assert_eq!(spans.len(), 4);
        assert_eq!(spans[2].status, SpanStatus::Error);
        assert_eq!(spans[2].error.as_ref().unwrap().http_status, Some(500));
        assert_eq!(spans[2].attributes["pagination.has_more"], json!(true));
        assert!(spans.iter().all(|s| s.input == Some(json!({"q": "x"}))));

        assert_eq!(ShortenedRun::of(&attributes), Some(left_out));
        let total = json_len(&spans) + json_len(&final_output) + json_len(&attributes);
        assert!(total <= 300_000);
    }

    #[test]
    fn inputs_and_then_the_final_answer_follow_when_results_are_not_enough() {
        let mut spans = vec![span("write", text(300_000), json!("ok"))];
        let mut final_output = text(300_000);
        let mut attributes = Map::new();

        let left_out =
            shorten_parts_to_fit(&mut spans, &mut final_output, &mut attributes, 100_000).unwrap();

        assert_eq!(left_out.results_not_stored, 2);
        assert_eq!(spans[0].output, Some(json!("ok")));
        assert_eq!(
            spans[0].input.as_ref().and_then(Value::as_str).unwrap(),
            "[Not stored: input too large to keep, 300000 bytes of text]"
        );
        assert!(is_too_large_note(&final_output));
    }

    #[test]
    fn a_second_pass_adds_to_the_mark() {
        let mut spans = vec![
            span("a", json!({}), text(300_000)),
            span("b", json!({}), text(100_000)),
        ];
        let mut final_output = json!("done");
        let mut attributes = Map::new();
        shorten_parts_to_fit(&mut spans, &mut final_output, &mut attributes, 200_000).unwrap();
        assert_eq!(ShortenedRun::of(&attributes).unwrap().results_not_stored, 1);

        shorten_parts_to_fit(&mut spans, &mut final_output, &mut attributes, 50_000).unwrap();
        let mark = ShortenedRun::of(&attributes).unwrap();
        assert_eq!(mark.results_not_stored, 2);
        assert!(mark.bytes_not_stored >= 400_000);
    }
}
