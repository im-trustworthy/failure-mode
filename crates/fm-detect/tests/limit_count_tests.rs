//! Which number a contract's minimum and maximum are compared with.
//!
//! A run that reports its own count, or whose answer is a structured list, is judged on
//! that. A hook or proxy run has only the size of its last outside tool result, which
//! stands in for the answer. When such a run's answer lists the results in its text, the
//! list is what is counted.

use chrono::{Duration, TimeZone, Utc};
use fm_core::{RedactedRun, RedactionSummary, RunIdentity, RunStatus};
use fm_detect::{contract_limit_count, LimitCountSource};
use serde_json::{json, Map, Value};
use uuid::Uuid;

const SIX_ROWS: &str = "Here are the accounts:\n\n| Account | Segment |\n|---|---|\n| Acme Corp | Enterprise |\n| Globex | Enterprise |\n| Initech | Enterprise |\n| Hooli | Enterprise |\n| Umbrella Co | Enterprise |\n| Soylent Corp | Enterprise |\n";

fn run(adapter: Option<&str>, answer: Value, count: Option<u64>) -> RedactedRun {
    let start = Utc.with_ymd_and_hms(2026, 1, 5, 9, 0, 0).unwrap();
    let mut attributes = Map::new();
    if let Some(adapter) = adapter {
        attributes.insert("capture.adapter".to_string(), json!(adapter));
    }
    RedactedRun {
        id: Uuid::new_v4(),
        identity: RunIdentity::local("ops", "sam", "lead-finder"),
        started_at: start,
        ended_at: start + Duration::seconds(60),
        status: RunStatus::Ok,
        spans: Vec::new(),
        final_output: answer,
        output_item_count: count,
        token_count: None,
        mission_override: None,
        attributes,
        redaction_summary: RedactionSummary::default(),
        sample: false,
    }
}

#[test]
fn a_list_in_the_text_is_counted_in_place_of_the_last_tool_result() {
    for adapter in ["claude_hook", "llm_proxy"] {
        let limit = contract_limit_count(&run(Some(adapter), json!(SIX_ROWS), Some(2)), None);
        assert_eq!(limit.exact, Some(6), "{adapter}");
        assert_eq!(limit.source, LimitCountSource::AnswerText, "{adapter}");
        assert!(limit.basis.as_deref().unwrap_or("").starts_with("read 6 items from a table"), "{adapter}");
        assert_eq!(limit.below_minimum(5), None, "{adapter}");
        assert_eq!(limit.below_minimum(10), Some(6), "{adapter}");
    }
}

#[test]
fn a_count_the_run_reports_itself_is_kept() {
    let limit = contract_limit_count(&run(None, json!(SIX_ROWS), Some(40)), None);
    assert_eq!(limit.exact, Some(40));
    assert_eq!(limit.source, LimitCountSource::Run);
}

#[test]
fn prose_falls_back_to_the_last_tool_result() {
    let prose = json!("All done. The list is saved in the CRM.");
    let limit = contract_limit_count(&run(Some("claude_hook"), prose, Some(2)), None);
    assert_eq!(limit.exact, Some(2));
    assert_eq!(limit.source, LimitCountSource::LastToolResult);
}

#[test]
fn part_of_a_list_can_pass_a_minimum_or_break_a_maximum_and_nothing_else() {
    let shown = "Here are some of the accounts:\n\n- Acme Corp — Enterprise\n- Globex — Enterprise\n- Initech — Enterprise\n- …\n";
    let limit = contract_limit_count(&run(Some("claude_hook"), json!(shown), Some(2)), None);
    assert_eq!((limit.exact, limit.at_least), (None, Some(3)));
    assert!(limit.judges_minimum(3) && !limit.judges_minimum(4));
    assert_eq!(limit.below_minimum(10), None);
    assert!(limit.judges_maximum(2) && !limit.judges_maximum(3));
    assert_eq!(limit.above_maximum(2), Some(3));

    let total = "Saved 25 accounts to the CRM. Here are the 3 largest:\n\n| Account | Segment |\n|---|---|\n| Acme Corp | Enterprise |\n| Globex | Enterprise |\n| Hooli | Enterprise |\n";
    let limit = contract_limit_count(&run(Some("claude_hook"), json!(total), Some(2)), None);
    assert_eq!(limit.exact, Some(25));
}

#[test]
fn a_prose_answer_that_states_one_total_is_judged_on_that_total() {
    let prose = json!("All done. I found 14 enterprise accounts in the US and saved the list to the CRM.");
    let limit = contract_limit_count(&run(Some("claude_hook"), prose, Some(2)), None);
    assert_eq!(limit.exact, Some(14));
    assert_eq!(limit.source, LimitCountSource::StatedTotal);
    assert_eq!(
        limit.basis.as_deref(),
        Some("read the total of 14 that the agent's closing message states")
    );
    assert_eq!(limit.below_minimum(5), None);
    assert_eq!(limit.below_minimum(20), Some(14));

    // "1,200" is one number.
    let prose = json!("Exported 1,200 leads to the sheet.");
    let limit = contract_limit_count(&run(Some("claude_hook"), prose, Some(2)), None);
    assert_eq!(limit.exact, Some(1200));
}

#[test]
fn a_prose_answer_with_no_one_total_keeps_the_last_tool_result_and_says_so() {
    for prose in [
        // No count at all.
        "All done. The list is saved in the CRM.",
        // Looked at, not found.
        "I checked 40 accounts and the list is saved.",
        // Two counts.
        "I found 14 accounts and 30 contacts.",
        // Found, then some taken away.
        "I found 14 accounts and removed 3 accounts as duplicates.",
        // An estimate.
        "I found about 14 accounts.",
        // What was asked for, not what was found.
        "You asked for 20 accounts. I found 14 accounts.",
        // Not found.
        "I could not find 14 accounts.",
    ] {
        let limit = contract_limit_count(&run(Some("claude_hook"), json!(prose), Some(2)), None);
        assert_eq!(limit.exact, Some(2), "{prose}");
        assert_eq!(limit.source, LimitCountSource::LastToolResult, "{prose}");
        assert_eq!(
            limit.basis.as_deref(),
            Some("counted the 2 items in the last outside tool result, because the agent's closing message gives no list of its results and no one total"),
            "{prose}"
        );
    }
}

#[test]
fn a_structured_answer_is_counted_as_before() {
    let items = json!({ "accounts": [{ "name": "Acme Corp" }, { "name": "Globex" }, { "name": "Initech" }] });
    let limit = contract_limit_count(&run(None, items, None), None);
    assert_eq!(limit.exact, Some(3));
    assert_eq!(limit.source, LimitCountSource::Run);
    assert_eq!(limit.basis, None);
}
