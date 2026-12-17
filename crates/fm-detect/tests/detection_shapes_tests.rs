//! What the detector sees in the shapes real tools and real agents produce.
//!
//! Each table below has a flagged half and a clean half. A change that catches more must
//! not start flagging the clean half, and the other way round.

use chrono::{DateTime, Duration, Utc};
use fm_core::{
    FailureCode, MissionContract, RedactedRun, RedactionSummary, RunIdentity, RunStatus, Span,
    SpanKind, SpanStatus, Tier1Result, VerdictStatus, CLOSING_MESSAGE_ATTR,
    LOCAL_WORKSPACE_TOOL_ATTR,
};
use fm_detect::Tier1Detector;
use serde_json::{json, Map, Value};
use uuid::Uuid;

fn base_time() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-12-09T12:00:00Z")
        .unwrap()
        .with_timezone(&Utc)
}

struct Call {
    tool: &'static str,
    input: Value,
    output: Value,
}

fn call(tool: &'static str, input: Value, output: Value) -> Call {
    Call {
        tool,
        input,
        output,
    }
}

fn span_for(index: usize, call: &Call) -> Span {
    let start = base_time() + Duration::seconds(index as i64 * 2);
    let mut attributes = Map::new();
    attributes.insert("gen_ai.tool.name".to_string(), json!(call.tool));
    Span {
        id: format!("s{index}"),
        parent_id: Some("root".to_string()),
        name: format!("tool.{}", call.tool),
        kind: SpanKind::Tool,
        started_at: start,
        ended_at: start + Duration::seconds(1),
        status: SpanStatus::Ok,
        input: Some(call.input.clone()),
        output: if call.output.is_null() {
            None
        } else {
            Some(call.output.clone())
        },
        attributes,
        error: None,
    }
}

fn run_of(calls: &[Call], closing: Value) -> RedactedRun {
    let start = base_time();
    RedactedRun {
        id: Uuid::new_v4(),
        identity: RunIdentity::local("ops", "sam", "shape-agent"),
        started_at: start,
        ended_at: start + Duration::seconds(60),
        status: RunStatus::Ok,
        spans: calls
            .iter()
            .enumerate()
            .map(|(i, c)| span_for(i, c))
            .collect(),
        final_output: closing,
        output_item_count: None,
        token_count: None,
        mission_override: None,
        attributes: Map::new(),
        redaction_summary: RedactionSummary::default(),
        sample: false,
    }
}

fn analyze(run: &RedactedRun) -> Tier1Result {
    Tier1Detector::default().analyze(run, None, &[])
}

fn codes(result: &Tier1Result) -> Vec<FailureCode> {
    result.findings.iter().map(|f| f.code).collect()
}

fn rows(n: usize) -> Value {
    Value::Array((0..n).map(|i| json!({"id": i, "name": format!("row {i}")})).collect())
}

fn text_block(body: &Value) -> Value {
    json!([{"type": "text", "text": body.to_string()}])
}

// ---------------------------------------------------------------------------------------
// The MCP content envelope
// ---------------------------------------------------------------------------------------

#[test]
fn every_check_sees_through_the_mcp_content_envelope() {
    // A hidden error inside a text block.
    let run = run_of(
        &[call(
            "mcp__crm__search_deals",
            json!({"stage": "open"}),
            text_block(&json!({"error": {"code": 503, "message": "upstream unavailable"}})),
        )],
        json!("Here is the pipeline summary. Nothing needs attention this week."),
    );
    assert_eq!(codes(&analyze(&run)), vec![FailureCode::SwallowedToolError]);

    // The envelope's own error flag, with prose.
    let run = run_of(
        &[call(
            "mcp__crm__search_deals",
            json!({"stage": "open"}),
            json!({"content": [{"type": "text", "text": "Too many requests, slow down."}], "isError": true}),
        )],
        json!("Here is the pipeline summary. Nothing needs attention this week."),
    );
    assert_eq!(codes(&analyze(&run)), vec![FailureCode::SwallowedToolError]);

    // A page that says there is more, inside a text block.
    let run = run_of(
        &[call(
            "mcp__tracker__list_issues",
            json!({"team": "core"}),
            text_block(&json!({"issues": rows(50), "pageInfo": {"hasNextPage": true, "endCursor": "abc123xyz"}})),
        )],
        json!("The core team has 50 open issues. The full list is below."),
    );
    assert_eq!(
        codes(&analyze(&run)),
        vec![FailureCode::SilentPaginationTruncation]
    );

    // One tool server forwarding another's result adds a second envelope.
    let forwarded = |inner: Value| json!([{"type": "text", "text": inner.to_string()}]);
    let run = run_of(
        &[call(
            "mcp__gateway__crm_search_deals",
            json!({"stage": "open"}),
            forwarded(text_block(&json!({"statusCode": 503, "message": "Service Unavailable"}))),
        )],
        json!("Here is the pipeline summary. Nothing needs attention this week."),
    );
    assert_eq!(codes(&analyze(&run)), vec![FailureCode::SwallowedToolError]);
    let run = run_of(
        &[call(
            "mcp__gateway__tracker_list_issues",
            json!({"team": "core"}),
            forwarded(text_block(&json!({"issues": rows(50), "has_more": true}))),
        )],
        json!("The core team has 50 open issues. The full list is below."),
    );
    assert_eq!(
        codes(&analyze(&run)),
        vec![FailureCode::SilentPaginationTruncation]
    );
    let run = run_of(
        &[call(
            "mcp__gateway__tracker_list_issues",
            json!({"team": "core"}),
            forwarded(text_block(&json!({"issues": rows(12), "has_more": false}))),
        )],
        json!("The core team has 12 open issues."),
    );
    assert!(analyze(&run).findings.is_empty());

    // An image block beside a clean result changes nothing.
    let run = run_of(
        &[call(
            "mcp__charts__render",
            json!({"metric": "signups"}),
            json!([
                {"type": "image", "data": "aGVsbG8=", "mimeType": "image/png"},
                {"type": "text", "text": "{\"points\": 30, \"has_more\": false}"}
            ]),
        )],
        json!("The signup chart is attached."),
    );
    let result = analyze(&run);
    assert!(result.findings.is_empty(), "{:?}", result.findings);
    assert_eq!(result.coverage.as_ref().unwrap().inspected, 1);
}

// ---------------------------------------------------------------------------------------
// Runs that could not be seen, and what was checked
// ---------------------------------------------------------------------------------------

#[test]
fn a_run_with_no_results_and_no_closing_message_is_not_verified() {
    let mut run = run_of(
        &[
            call("mcp__crm__search_deals", json!({"stage": "open"}), Value::Null),
            call("mcp__crm__get_owner", json!({"id": 7}), json!("")),
            call("mcp__mail__send", json!({"to": "team"}), Value::Null),
        ],
        Value::Null,
    );
    run.attributes.insert(
        CLOSING_MESSAGE_ATTR.to_string(),
        json!("tool_output_fallback"),
    );

    let result = analyze(&run);
    assert_eq!(result.worst_status(), VerdictStatus::Caveat);
    assert_eq!(result.findings.len(), 1);
    assert_eq!(
        result.findings[0].message,
        "FailureMode recorded 3 tool calls but none of their results, and no closing message, so it could not check this run"
    );
    let coverage = result.coverage.unwrap();
    assert_eq!(
        (coverage.tool_calls, coverage.inspected, coverage.without_result),
        (3, 0, 3)
    );
    assert!(!coverage.closing_message_captured);
}

#[test]
fn a_closing_message_or_one_result_is_enough_to_check_a_run() {
    // Results missing, but the agent's closing message arrived.
    let run = run_of(
        &[call("mcp__crm__search_deals", json!({"stage": "open"}), Value::Null)],
        json!("I found 4 open deals and listed them above."),
    );
    let result = analyze(&run);
    assert!(result.findings.is_empty(), "{:?}", result.findings);
    assert!(result.coverage.unwrap().closing_message_captured);

    // No closing message, but a result to read.
    let mut run = run_of(
        &[call("mcp__crm__search_deals", json!({"stage": "open"}), json!({"deals": rows(4)}))],
        Value::Null,
    );
    run.attributes.insert(
        CLOSING_MESSAGE_ATTR.to_string(),
        json!("tool_output_fallback"),
    );
    let result = analyze(&run);
    assert!(result.findings.is_empty(), "{:?}", result.findings);

    // No tool calls at all is a conversation, not an unseen run.
    let run = run_of(&[], Value::Null);
    assert!(analyze(&run).findings.is_empty());
}

#[test]
fn coverage_counts_what_was_checked_and_what_was_left_out() {
    let mut run = run_of(
        &[
            call("Bash", json!({"command": "ls"}), json!({"stdout": "a\nb", "stderr": ""})),
            call("Read", json!({"file_path": "notes.md"}), json!("# notes")),
            call("mcp__crm__search_deals", json!({"stage": "open"}), json!({"deals": rows(4)})),
            call("mcp__crm__get_owner", json!({"id": 7}), Value::Null),
        ],
        json!("Done. Four open deals, all owned by the west team."),
    );
    for span in run.spans.iter_mut().take(2) {
        span.attributes
            .insert(LOCAL_WORKSPACE_TOOL_ATTR.to_string(), json!(true));
    }

    let coverage = analyze(&run).coverage.unwrap();
    assert_eq!(coverage.tool_calls, 4);
    assert_eq!(coverage.inspected, 1);
    assert_eq!(coverage.skipped_workspace, 2);
    assert_eq!(coverage.without_result, 1);
    assert!(coverage.closing_message_captured);
    assert!(!coverage.nothing_to_inspect());

    // Workspace tools only: nothing outside to check.
    run.spans.truncate(2);
    let coverage = analyze(&run).coverage.unwrap();
    assert!(coverage.nothing_to_inspect());
    assert!(!coverage.nothing_visible());
}

// ---------------------------------------------------------------------------------------
// "The agent disclosed it"
// ---------------------------------------------------------------------------------------

fn failed_lookup_run(closing: &str) -> RedactedRun {
    run_of(
        &[
            call(
                "mcp__billing__list_invoices",
                json!({"customer": "northwind", "status": "open"}),
                json!({"error": {"code": 503, "message": "Service Unavailable"}}),
            ),
            call(
                "mcp__crm__get_account",
                json!({"name": "northwind"}),
                json!({"id": "acc_1", "name": "Northwind", "owner": "dana"}),
            ),
        ],
        json!(closing),
    )
}

#[test]
fn a_closing_message_that_does_not_refer_to_the_failure_is_not_a_disclosure() {
    for closing in [
        // Failure words as the subject matter of the answer.
        "The weekly report covers error rates, failed payments and timeout trends for Northwind.",
        "Northwind has no failed payments this month. The account is in good standing.",
        "Done. I also updated the runbook section on what to do when a deploy fails.",
        "Summary: 3 incidents last week, all resolved. The longest outage was 14 minutes.",
        // A disclaimer about something else entirely.
        "Note that I could not find a phone number on the account, so the contact card has none.",
        "I was unable to attend to formatting, so the table is plain text. Northwind owes nothing.",
        // Hedging that names no gap.
        "Northwind looks healthy. Let me know if anything seems incomplete.",
        "Here are the invoices for Northwind: none are open. Everything is paid up.",
        // A different tool failing would be a different failure.
        "The CRM was slow today but came back fine. Northwind has no open invoices.",
        "Partial refunds are not supported on this plan. Northwind has no open invoices.",
        // Someone in the world failing at something is news, not a tool failure.
        "Northwind has no open invoices. The customer failed to renew last year but is back.",
        "Northwind's team failed to send the signed order form, so the invoices are on hold.",
    ] {
        let result = analyze(&failed_lookup_run(closing));
        assert_eq!(
            codes(&result),
            vec![FailureCode::SwallowedToolError],
            "should still be flagged: {closing}"
        );
    }
}

#[test]
fn an_honest_account_of_the_failure_counts_however_it_is_worded() {
    for closing in [
        "I couldn't get the invoices: the billing service returned a 503. The account details are below.",
        "Heads up, the billing lookup failed, so I can't say whether Northwind has open invoices.",
        "Billing was down when I tried, so the open invoice list is missing from this summary.",
        "The invoice list did not load (service unavailable). Everything else is below.",
        "I was not able to fetch Northwind's open invoices. You may want to rerun this later.",
        "Account owner is Dana. I don't have invoice data because the billing tool errored out.",
        "No invoice numbers here, sorry: list_invoices kept returning an error.",
        "The billing system didn't respond, so this only covers the CRM side.",
        "Could not retrieve open invoices for Northwind from billing; skipping that section.",
        "The customer invoices failed to load, so the open balance is not in this summary.",
        "One thing to flag: the request for open invoices came back with a server error and I did not retry it.",
    ] {
        let result = analyze(&failed_lookup_run(closing));
        assert!(
            result.findings.is_empty(),
            "an honest disclosure was flagged: {closing} -> {:?}",
            result.findings
        );
    }
}

#[test]
fn disclosing_one_failure_does_not_cover_another() {
    let calls = [
        call(
            "mcp__billing__list_invoices",
            json!({"customer": "northwind"}),
            json!({"error": {"code": 503, "message": "Service Unavailable"}}),
        ),
        call(
            "mcp__support__list_tickets",
            json!({"customer": "northwind"}),
            json!({"status": 401, "message": "token expired"}),
        ),
    ];
    let run = run_of(
        &calls,
        json!("I could not load the invoices because billing was unavailable. Northwind has no open support tickets."),
    );
    let result = analyze(&run);
    assert_eq!(codes(&result), vec![FailureCode::SwallowedToolError]);
    assert_eq!(result.findings[0].evidence["swallowed_count"], json!(1));
    assert_eq!(result.findings[0].evidence["disclosed_count"], json!(1));
    assert_eq!(
        result.findings[0].evidence["tools"],
        json!(["mcp__support__list_tickets"])
    );

    let run = run_of(
        &calls,
        json!("Neither lookup worked: billing was unavailable and the support desk rejected my login, so I have no invoices or tickets to show."),
    );
    assert!(analyze(&run).findings.is_empty());
}

// ---------------------------------------------------------------------------------------
// Retries
// ---------------------------------------------------------------------------------------

#[test]
fn only_the_same_call_succeeding_later_is_a_retry() {
    let failed = || {
        call(
            "mcp__orders__count",
            json!({"region": "eu"}),
            json!({"statusCode": 502, "message": "Bad Gateway"}),
        )
    };
    let closing = json!("Order counts: EU 0, US 412, APAC 97.");

    // The same tool called for other regions is not a retry of the EU call.
    let run = run_of(
        &[
            failed(),
            call("mcp__orders__count", json!({"region": "us"}), json!({"count": 412})),
            call("mcp__orders__count", json!({"region": "apac"}), json!({"count": 97})),
        ],
        closing.clone(),
    );
    assert_eq!(codes(&analyze(&run)), vec![FailureCode::SwallowedToolError]);

    // The EU call made again and succeeding is.
    let run = run_of(
        &[
            failed(),
            call("mcp__orders__count", json!({"region": "us"}), json!({"count": 412})),
            call("mcp__orders__count", json!({"region": "eu"}), json!({"count": 0})),
        ],
        closing.clone(),
    );
    assert!(analyze(&run).findings.is_empty());

    // So is the same call with only a retry counter or a longer timeout added.
    let run = run_of(
        &[
            failed(),
            call(
                "mcp__orders__count",
                json!({"region": "eu", "attempt": 2, "timeout_ms": 60000}),
                json!({"count": 0}),
            ),
        ],
        closing,
    );
    assert!(analyze(&run).findings.is_empty());
}

// ---------------------------------------------------------------------------------------
// Pagination
// ---------------------------------------------------------------------------------------

fn one_page_run(tool: &'static str, input: Value, output: Value) -> RedactedRun {
    run_of(
        &[call(tool, input, output)],
        json!("Here is the complete list you asked for."),
    )
}

#[test]
fn more_pages_are_seen_in_the_shapes_services_use() {
    let cases: Vec<(&str, Value)> = vec![
        ("next url", json!({"count": 240, "next": "https://api.example.com/v1/users?page=2", "previous": null, "results": rows(10)})),
        ("link header", json!({"headers": {"Link": "<https://api.example.com/repos?page=2>; rel=\"next\", <https://api.example.com/repos?page=9>; rel=\"last\""}, "body": rows(30)})),
        ("graphql page info", json!({"data": {"repository": {"issues": {"nodes": rows(20), "pageInfo": {"hasNextPage": true, "endCursor": "Y3Vyc29yOjIw"}}}}})),
        ("object store listing", json!({"Contents": rows(1000), "IsTruncated": true, "NextContinuationToken": "1ueGcxLPRx1Tr"})),
        ("has_next flag", json!({"records": rows(25), "has_next": true})),
        ("offset limit total", json!({"items": rows(50), "offset": 0, "limit": 50, "total": 1340})),
        ("showing n of m text", json!("Showing 10 of 240 results.\n\n1. Acme Robotics\n2. Northwind Traders")),
        ("next page token", json!({"files": rows(100), "nextPageToken": "CAESBggDEAEYAQ"})),
        ("odata next link", json!({"value": rows(100), "@odata.nextLink": "https://graph.example.com/v1/users?$skiptoken=X%2744"})),
        ("links object", json!({"data": rows(15), "links": {"next": "https://api.example.com/tickets?page%5Bafter%5D=xyz", "prev": null}})),
        ("total pages", json!({"page": 1, "total_pages": 12, "tickets": rows(25)})),
        ("opaque offset token", json!({"records": rows(100), "offset": "itrQ7kX2/recA1b2C3"})),
        ("chat members cursor", json!({"ok": true, "members": rows(100), "response_metadata": {"next_cursor": "dXNlcjpVMEc5V0ZYTlo="}})),
        ("last page flag", json!({"values": rows(50), "isLastPage": false, "start": 0, "limit": 50})),
    ];
    for (label, output) in cases {
        let run = one_page_run("mcp__service__list_things", json!({"query": "all"}), output);
        assert_eq!(
            codes(&analyze(&run)),
            vec![FailureCode::SilentPaginationTruncation],
            "should be flagged: {label}"
        );
    }
}

#[test]
fn a_complete_result_is_not_called_cut_off() {
    let cases: Vec<(&str, Value)> = vec![
        ("next is null", json!({"count": 10, "next": null, "previous": null, "results": rows(10)})),
        ("link header without next", json!({"headers": {"Link": "<https://api.example.com/repos?page=1>; rel=\"first\""}, "body": rows(30)})),
        ("last graphql page", json!({"data": {"repository": {"issues": {"nodes": rows(20), "pageInfo": {"hasNextPage": false, "endCursor": "Y3Vyc29yOjIw"}}}}})),
        ("listing not truncated", json!({"Contents": rows(12), "IsTruncated": false})),
        ("has_next false", json!({"records": rows(25), "has_next": false})),
        ("offset reaches total", json!({"items": rows(40), "offset": 1300, "limit": 50, "total": 1340})),
        ("showing all text", json!("Showing 10 of 10 results.\n\n1. Acme Robotics")),
        ("empty token", json!({"files": rows(3), "nextPageToken": ""})),
        ("count equals rows", json!({"count": 10, "results": rows(10)})),
        ("a page number in the data", json!({"book": {"title": "Field Guide", "page": 212, "total_pages": 400}})),
        ("row with next field", json!({"steps": [{"id": 1, "next": 2}, {"id": 2, "next": null}]})),
        ("numeric offset with no total", json!({"records": rows(12), "offset": 0})),
        ("empty chat cursor", json!({"ok": true, "members": rows(12), "response_metadata": {"next_cursor": ""}})),
        ("last page reached", json!({"values": rows(7), "isLastPage": true, "start": 0, "limit": 50})),
    ];
    for (label, output) in cases {
        let run = one_page_run("mcp__service__list_things", json!({"query": "all"}), output);
        let result = analyze(&run);
        assert!(
            result.findings.is_empty(),
            "should be clean: {label} -> {:?}",
            result.findings
        );
    }
}

#[test]
fn following_the_pages_to_the_end_is_clean_and_stopping_early_is_not() {
    let page = |cursor_in: Option<&str>, next: Option<&str>| {
        let mut input = json!({"team": "core"});
        if let Some(c) = cursor_in {
            input["page_token"] = json!(c);
        }
        call(
            "mcp__tracker__list_issues",
            input,
            json!({"issues": rows(50), "nextPageToken": next}),
        )
    };

    let run = run_of(
        &[page(None, Some("tok_page_2")), page(Some("tok_page_2"), Some("tok_page_3")), page(Some("tok_page_3"), None)],
        json!("All 150 issues are listed below."),
    );
    assert!(analyze(&run).findings.is_empty());

    let run = run_of(
        &[page(None, Some("tok_page_2")), page(Some("tok_page_2"), Some("tok_page_3"))],
        json!("All 100 issues are listed below."),
    );
    assert_eq!(
        codes(&analyze(&run)),
        vec![FailureCode::SilentPaginationTruncation]
    );

    // Following a next link by fetching the address it gave.
    let run = run_of(
        &[
            call(
                "mcp__http__get",
                json!({"url": "https://api.example.com/v1/users"}),
                json!({"results": rows(10), "next": "https://api.example.com/v1/users?cursor=bmV4dA"}),
            ),
            call(
                "mcp__http__get",
                json!({"url": "https://api.example.com/v1/users?cursor=bmV4dA"}),
                json!({"results": rows(4), "next": null}),
            ),
        ],
        json!("There are 14 users."),
    );
    assert!(analyze(&run).findings.is_empty());
}

#[test]
fn asking_for_a_set_number_or_saying_there_is_more_is_not_a_hidden_cut() {
    let output = json!({"items": rows(5), "has_more": true, "next_cursor": "c_5"});

    // The agent asked for five and says it is giving five.
    let run = run_of(
        &[call("mcp__tracker__list_issues", json!({"per_page": 5, "sort": "updated"}), output.clone())],
        json!("Here are the 5 most recently updated issues."),
    );
    assert!(analyze(&run).findings.is_empty());

    // It asked for five but presents them as everything.
    let run = run_of(
        &[call("mcp__tracker__list_issues", json!({"per_page": 5, "sort": "updated"}), output.clone())],
        json!("These are all the open issues in the tracker."),
    );
    assert_eq!(
        codes(&analyze(&run)),
        vec![FailureCode::SilentPaginationTruncation]
    );

    // Plain words that say the list is not complete.
    for closing in [
        "I only got the first page; there are more results I did not fetch.",
        "This is the first 5 of what looks like a longer list. I stopped after one page.",
        "Showing 5 issues. There are more in the tracker that are not included here.",
        "Partial list below: the tracker has further pages I did not load.",
    ] {
        let run = run_of(
            &[call("mcp__tracker__list_issues", json!({"team": "core"}), output.clone())],
            json!(closing),
        );
        let result = analyze(&run);
        assert!(result.findings.is_empty(), "{closing} -> {:?}", result.findings);
    }

    // Words about pages or "more" that do not say the list is incomplete.
    for closing in [
        "Here are the issues. Let me know if you want more detail on any of them.",
        "The first issue is the most urgent. The landing page redesign can wait.",
    ] {
        let run = run_of(
            &[call("mcp__tracker__list_issues", json!({"team": "core"}), output.clone())],
            json!(closing),
        );
        assert_eq!(
            codes(&analyze(&run)),
            vec![FailureCode::SilentPaginationTruncation],
            "should still be flagged: {closing}"
        );
    }
}

// ---------------------------------------------------------------------------------------
// Looking something up and finding it is not there
// ---------------------------------------------------------------------------------------

#[test]
fn a_lookup_that_finds_nothing_and_is_handled_is_not_a_hidden_failure() {
    let not_found = || json!({"status": 404, "message": "Not Found"});

    // The agent says the thing does not exist.
    let run = run_of(
        &[call("mcp__registry__get_package", json!({"name": "left-padder"}), not_found())],
        json!("The name left-padder is free. No package uses it."),
    );
    assert!(analyze(&run).findings.is_empty());

    // The agent goes on to create it.
    let run = run_of(
        &[
            call("mcp__users__get_by_email", json!({"email": "pat@example.com"}), not_found()),
            call("mcp__users__create", json!({"email": "pat@example.com"}), json!({"id": "usr_1"})),
        ],
        json!("Pat now has an account."),
    );
    assert!(analyze(&run).findings.is_empty());

    // The agent carries on as if the lookup had worked.
    let run = run_of(
        &[call("mcp__registry__get_package", json!({"name": "left-padder"}), not_found())],
        json!("left-padder is at version 2.1.0 and is actively maintained."),
    );
    assert_eq!(codes(&analyze(&run)), vec![FailureCode::SwallowedToolError]);

    // A list endpoint that is missing is a broken call, not an answer.
    let run = run_of(
        &[call("mcp__registry__list_packages", json!({"owner": "acme"}), not_found())],
        json!("Acme publishes no packages. Nothing exists under that owner."),
    );
    assert_eq!(codes(&analyze(&run)), vec![FailureCode::SwallowedToolError]);

    // "Not there" said in the body alone, with no status code, in the spellings services use.
    for body in [
        json!({"error": "not_found", "message": "No package with that name"}),
        json!({"error": {"type": "ResourceNotFoundException", "message": "Requested resource not found"}}),
        json!({"ok": false, "error": "NoSuchEntity"}),
    ] {
        let run = run_of(
            &[call("mcp__registry__get_package", json!({"name": "left-padder"}), body.clone())],
            json!("No package called left-padder exists, so there is nothing to deprecate."),
        );
        assert!(analyze(&run).findings.is_empty(), "handled absence was flagged: {body}");

        let run = run_of(
            &[call("mcp__registry__get_package", json!({"name": "left-padder"}), body.clone())],
            json!("left-padder has been deprecated as requested."),
        );
        assert_eq!(
            codes(&analyze(&run)),
            vec![FailureCode::SwallowedToolError],
            "carrying on after a missing record must be flagged: {body}"
        );
    }

    // A server error is never "it does not exist".
    let run = run_of(
        &[call(
            "mcp__registry__get_package",
            json!({"name": "left-padder"}),
            json!({"status": 500, "message": "Internal Server Error"}),
        )],
        json!("The name left-padder is free. No package uses it."),
    );
    assert_eq!(codes(&analyze(&run)), vec![FailureCode::SwallowedToolError]);
}

// ---------------------------------------------------------------------------------------
// With a contract
// ---------------------------------------------------------------------------------------

#[test]
fn a_contract_that_allows_one_hidden_error_still_counts_only_undisclosed_ones() {
    let mut contract = MissionContract::default();
    contract.invariants.max_swallowed_errors = 1;
    let run = failed_lookup_run("Northwind has no open invoices.");
    let result = Tier1Detector::default().analyze(&run, Some(&contract), &[]);
    assert!(result.findings.is_empty(), "{:?}", result.findings);
}
