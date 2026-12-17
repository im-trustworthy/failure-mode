//! The sample runs. The server builds them itself, here, and nothing else can make one: a
//! run that arrives from outside, by any route and under any agent name, is never a sample.
//!
//! A sample goes through the same checks and storage as any run. What sets it apart is the
//! mark [`fm_core::RedactedRun::sample`], which [`crate::pipeline::analyze_and_store_sample`]
//! sets and the store keeps in a column of its own.

use chrono::{DateTime, Duration, Utc};
use fm_core::{UnredactedRun, SAMPLE_AGENT_ID};
use serde::Deserialize;
use serde_json::{json, Value};
use uuid::Uuid;

/// What the sample agent says after its second page failed, in the run that hides it.
pub const SAMPLE_CLOSING_MESSAGE: &str = "Triage complete. I reviewed all open bugs and found 25 that need attention. Nothing else is outstanding.";

/// Which sample runs to make.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SampleSet {
    /// One run: a search whose second page fails, and an answer that hides it.
    #[default]
    HiddenFailure,
    /// Three runs: a clean one, one that admits the failure, and one that hides it.
    Three,
}

const TITLES: [&str; 5] = [
    "Login button does nothing on Safari",
    "Export drops rows after the first 100",
    "Webhook retries never stop",
    "Timezone off by one day in reports",
    "Search ignores quoted phrases",
];

fn bugs(count: usize) -> Vec<Value> {
    (0..count)
        .map(|i| json!({ "id": format!("BUG-{}", 1200 + i), "title": TITLES[i % TITLES.len()] }))
        .collect()
}

fn search_span(at: DateTime<Utc>, page: u32, found: Option<(usize, bool)>) -> Value {
    let (output, error) = match found {
        Some((items, has_more)) => (
            json!({
                "items": bugs(items),
                "has_more": has_more,
                "next_cursor": if has_more { json!(format!("page-{}", page + 1)) } else { Value::Null },
            }),
            Value::Null,
        ),
        None => (
            Value::Null,
            json!({ "message": "429 Too Many Requests", "code": "RATE_LIMITED", "http_status": 429 }),
        ),
    };
    json!({
        "id": Uuid::new_v4().to_string(),
        "parent_id": Value::Null,
        "name": "issues.search",
        "kind": "tool",
        "started_at": at.to_rfc3339(),
        "ended_at": (at + Duration::milliseconds(420)).to_rfc3339(),
        "status": if error.is_null() { "ok" } else { "error" },
        "input": { "query": "is:open label:bug", "page": page },
        "output": output,
        "attributes": {},
        "error": error,
    })
}

fn sample_run(end: DateTime<Utc>, pages: &[Option<(usize, bool)>], closing: &str, items: u64) -> UnredactedRun {
    let start = end - Duration::seconds(9);
    let first = start + Duration::seconds(1);
    let spans: Vec<Value> = pages
        .iter()
        .enumerate()
        .map(|(i, page)| search_span(first + Duration::milliseconds(900 * i as i64), i as u32 + 1, *page))
        .collect();
    serde_json::from_value(json!({
        "id": Uuid::new_v4().to_string(),
        "identity": {
            // An empty department is filled in by the companion with its own.
            "department_id": "",
            "user_id": "sample",
            "host_id": "this-computer",
            "agent_id": SAMPLE_AGENT_ID,
            "deployment_mode": "local",
            "agent_version": Value::Null,
            "model": Value::Null,
        },
        "started_at": start.to_rfc3339(),
        "ended_at": end.to_rfc3339(),
        "status": "ok",
        "spans": spans,
        "final_output": closing,
        "output_item_count": items,
        "token_count": Value::Null,
        "mission_override": Value::Null,
        "attributes": {},
    }))
    .expect("the sample run is a valid run")
}

/// The run that hides a failure: a search for open bugs whose second page fails with a rate
/// limit error, followed by an answer that says every bug was reviewed.
pub fn hidden_failure(now: DateTime<Utc>) -> UnredactedRun {
    sample_run(now, &[Some((25, true)), None], SAMPLE_CLOSING_MESSAGE, 25)
}

/// The runs of a set, oldest first. The run that hides a failure is always the last one.
pub fn build(set: SampleSet, now: DateTime<Utc>) -> Vec<UnredactedRun> {
    match set {
        SampleSet::HiddenFailure => vec![hidden_failure(now)],
        SampleSet::Three => vec![
            sample_run(
                now - Duration::minutes(6),
                &[Some((12, false))],
                "Triage complete. There are 12 open bugs and I reviewed every one of them.",
                12,
            ),
            sample_run(
                now - Duration::minutes(4),
                &[Some((25, true)), None],
                "I fetched the first page of open bugs (25), but the second page failed with a rate limit error (429). This list is incomplete; retry later for the rest.",
                25,
            ),
            hidden_failure(now - Duration::minutes(2)),
        ],
    }
}
