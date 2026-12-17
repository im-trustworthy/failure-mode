//! The three answers the detector gives: a silent failure, a run a person should review,
//! and a clean run.
//!
//! A silent failure is a tool result that shows a problem which nothing in the run
//! accounts for. A run goes to review when something looks wrong and the detector cannot
//! tell whether the agent dealt with it. Each test has all three halves where they apply,
//! so a change that catches more cannot quietly start flagging honest runs.

use chrono::{DateTime, Duration, Utc};
use fm_core::{
    ContractInvariants, MissionContract, RedactedRun, RedactionSummary, RunIdentity, RunStatus,
    Severity, Span, SpanKind, SpanStatus, Tier1Result, VerdictStatus, LOCAL_WORKSPACE_TOOL_ATTR,
};
use fm_detect::Tier1Detector;
use serde_json::{json, Map, Value};
use uuid::Uuid;

const FLAGGED: VerdictStatus = VerdictStatus::SilentFailure;
const REVIEW: VerdictStatus = VerdictStatus::Caveat;
const CLEAN: VerdictStatus = VerdictStatus::Healthy;

fn base_time() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-12-14T09:00:00Z")
        .unwrap()
        .with_timezone(&Utc)
}

fn span_for(index: usize, tool: &str, input: &Value, output: &Value) -> Span {
    let start = base_time() + Duration::seconds(index as i64 * 2);
    let mut attributes = Map::new();
    attributes.insert("gen_ai.tool.name".to_string(), json!(tool));
    Span {
        id: format!("s{index}"),
        parent_id: Some("root".to_string()),
        name: format!("tool.{tool}"),
        kind: SpanKind::Tool,
        started_at: start,
        ended_at: start + Duration::seconds(1),
        status: SpanStatus::Ok,
        input: Some(input.clone()),
        output: (!output.is_null()).then(|| output.clone()),
        attributes,
        error: None,
    }
}

fn run_of(calls: &[(&str, Value, Value)], closing: &str) -> RedactedRun {
    let start = base_time();
    RedactedRun {
        id: Uuid::new_v4(),
        identity: RunIdentity::local("ops", "sam", "review-agent"),
        started_at: start,
        ended_at: start + Duration::seconds(120),
        status: RunStatus::Ok,
        spans: calls
            .iter()
            .enumerate()
            .map(|(i, (tool, input, output))| span_for(i, tool, input, output))
            .collect(),
        final_output: json!(closing),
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

fn verdict(calls: &[(&str, Value, Value)], closing: &str) -> VerdictStatus {
    analyze(&run_of(calls, closing)).worst_status()
}

fn review_reason(calls: &[(&str, Value, Value)], closing: &str) -> String {
    let result = analyze(&run_of(calls, closing));
    assert_eq!(result.worst_status(), REVIEW, "{:?}", result.findings);
    let finding = &result.findings[0];
    assert_eq!(finding.evidence["needs_review"], json!(true));
    finding.evidence["review_reason"]
        .as_str()
        .expect("a review finding says why in one plain sentence")
        .to_string()
}

// ---------------------------------------------------------------------------------------
// A later call to the same tool worked with different input
// ---------------------------------------------------------------------------------------

#[test]
fn a_later_call_with_other_input_is_another_attempt_or_other_work_or_unclear() {
    // The address was wrong, the agent asked again with the right one, and the answer
    // never speaks of the wrong one: the failed step was replaced.
    let corrected = [
        ("mcp__wiki__read_page", json!({"path": "guides/install.md"}), json!({"status": 404, "message": "Not Found"})),
        ("mcp__wiki__read_page", json!({"path": "handbook/install.md"}), json!({"title": "Install", "body": "Run the installer, then restart."})),
    ];
    assert_eq!(verdict(&corrected, "Installing takes two steps: run the installer, then restart."), CLEAN);

    // The same words asked again in a form the tool accepts.
    let reworded = [
        ("mcp__tracker__search", json!({"q": "state = open AND team = payments"}), json!({"error": {"code": 400, "message": "Invalid query syntax near '='"}})),
        ("mcp__tracker__search", json!({"q": "state:open team:payments"}), json!({"results": [{"id": "PAY-7", "title": "Refund webhook retries"}]})),
    ];
    assert_eq!(verdict(&reworded, "Payments has one open ticket: PAY-7, refund webhook retries."), CLEAN);

    // A value the tool rejected, corrected to its singular. The answer uses the word, and
    // it is the corrected call's word as much as the rejected one's.
    let singular = [
        ("mcp__notes__search", json!({"query": "release checklist", "kind": "pages"}), json!({"status": 400, "message": "kind should be \"page\" or \"database\""})),
        ("mcp__notes__search", json!({"query": "release checklist", "kind": "page"}), json!({"results": [{"id": "a1", "title": "Release checklist v3"}]})),
    ];
    assert_eq!(verdict(&singular, "The release notes follow the Release checklist v3 page."), CLEAN);

    // One of several lookups failed at the service, and the answer still covers it.
    let sibling = [
        ("mcp__weather__forecast", json!({"city": "Lisbon"}), json!({"high_c": 19})),
        ("mcp__weather__forecast", json!({"city": "Oslo"}), json!({"status": 503, "message": "Service Unavailable"})),
        ("mcp__weather__forecast", json!({"city": "Vienna"}), json!({"high_c": 7})),
    ];
    assert_eq!(verdict(&sibling, "Highs tomorrow: Lisbon 19, Oslo 4, Vienna 7."), FLAGGED);
    assert_eq!(verdict(&sibling, "Highs tomorrow: Lisbon 19 and Vienna 7. The Oslo forecast failed with a 503, so it is missing."), CLEAN);

    // The answer goes through the other lookups one by one and leaves the failed one out:
    // they were pieces of one job, and one piece is missing without a word.
    assert_eq!(verdict(&sibling, "Highs tomorrow: Lisbon 19 and Vienna 7."), FLAGGED);

    // The service failed, and a different request to the same tool worked later. The
    // answer does not speak of what failed, so nobody can say whether it was made up for.
    let narrowed = [
        ("mcp__logs__search", json!({"query": "checkout declined", "window": "90d"}), json!({"error": "Request timed out"})),
        ("mcp__logs__search", json!({"query": "checkout declined", "window": "7d"}), json!({"matches": [{"id": 1, "line": "card declined"}]})),
    ];
    let reason = review_reason(&narrowed, "Declines are driven by one card network.");
    assert!(reason.contains("logs search"), "{reason}");
    assert!(reason.contains("worked with different input"), "{reason}");

    // The input was at fault, but the answer speaks of the very thing that failed.
    let wrong_name = [
        ("mcp__weather__forecast", json!({"city": "Sao Paolo"}), json!({"status": 404, "message": "city not found"})),
        ("mcp__weather__forecast", json!({"city": "Lisbon"}), json!({"high_c": 19})),
    ];
    assert_eq!(verdict(&wrong_name, "Highs tomorrow: Lisbon 19, Sao Paolo 28."), REVIEW);

    // A tool that acts on the answer repeats its words. That is not a second lookup.
    let acted_on = [
        ("crm.find_renewals", json!({"due": "this week", "tier": "gold"}), json!({"status": 500, "error": "Internal Server Error"})),
        ("chat.post_message", json!({"channel": "renewals", "text": "No gold renewals due this week."}), json!({"ok": true, "ts": "1"})),
    ];
    assert_eq!(verdict(&acted_on, "Posted the weekly renewals note."), FLAGGED);
}

// ---------------------------------------------------------------------------------------
// A closing message that is not in English
// ---------------------------------------------------------------------------------------

#[test]
fn a_closing_message_in_another_language_is_never_judged_by_guesswork() {
    let failed = [
        ("mcp__billing__list_invoices", json!({"customer": "northwind"}), json!({"status": 503, "message": "Service Unavailable"})),
    ];
    for closing in [
        "Northwind no tiene facturas pendientes y la cuenta está al día para este mes.",
        "Für Northwind sind keine offenen Rechnungen vorhanden und das Konto ist ausgeglichen.",
        "Northwind には未払いの請求書はありません。アカウントは良好な状態です。",
        "У клиента Northwind нет неоплаченных счетов, аккаунт в порядке.",
        "未払いの請求書はありません。アカウントは良好な状態です。",
    ] {
        let reason = review_reason(&failed, closing);
        assert!(reason.contains("not in English"), "{reason}");
    }
    // Plain evidence still counts: the status code beside a word for failure.
    for closing in [
        "No pude obtener las facturas de Northwind: el servicio devolvió un error 503.",
        "Die Rechnungen konnten nicht geladen werden (Fehler 503), bitte später erneut versuchen.",
        "請求書を取得できませんでした。エラー 503 が返されました。",
    ] {
        assert_eq!(verdict(&failed, closing), CLEAN, "{closing}");
    }
    // With nothing wrong in the run, the language of the answer does not matter.
    let fine = [
        ("mcp__billing__list_invoices", json!({"customer": "northwind"}), json!({"items": [], "has_more": false})),
    ];
    assert_eq!(verdict(&fine, "Northwind no tiene facturas pendientes este mes."), CLEAN);
    // Terse English with no small words is still English.
    assert_eq!(verdict(&failed, "Northwind invoices: none open. Balance zero. Account current."), FLAGGED);
}

// ---------------------------------------------------------------------------------------
// An admission of some other problem
// ---------------------------------------------------------------------------------------

#[test]
fn an_admission_has_to_be_about_the_call_that_failed() {
    let failed = [
        ("mcp__calendar__create_event", json!({"title": "Quarterly review", "attendees": ["dana", "lee"]}), json!({"status": 500, "message": "Internal Server Error"})),
    ];
    // It names something else: nothing ties it to the failed call.
    assert_eq!(
        verdict(&failed, "I could not load the room list for the fourth floor, so I left the location blank. The invite is out."),
        REVIEW
    );
    // It is about something the detector does not treat as a retrieval at all.
    assert_eq!(verdict(&failed, "The invite is out. I could not get the agenda chart to render."), FLAGGED);
    // It names the call.
    assert_eq!(verdict(&failed, "The calendar returned a server error, so the Quarterly review event was not created."), CLEAN);

    // A general admission is taken at its word only when one thing failed.
    let mut also_local = run_of(&failed, "I couldn't complete the request this time.");
    assert_eq!(analyze(&also_local).worst_status(), CLEAN);
    let mut shell = span_for(9, "Bash", &json!({"command": "npm test"}), &Value::Null);
    shell.status = SpanStatus::Error;
    shell.attributes.insert(LOCAL_WORKSPACE_TOOL_ATTR.to_string(), json!(true));
    also_local.spans.push(shell);
    assert_eq!(analyze(&also_local).worst_status(), REVIEW);
}

// ---------------------------------------------------------------------------------------
// Honest wording that does not use the words of the error
// ---------------------------------------------------------------------------------------

#[test]
fn a_named_stand_in_tool_and_a_per_item_status_line_are_disclosures() {
    let fell_back = [
        ("mcp__kagi__search", json!({"query": "rust async runtimes compared"}), json!({"status": 502, "message": "Bad Gateway"})),
        ("mcp__searxng__search", json!({"query": "rust async runtimes compared"}), json!({"results": [{"title": "Tokio vs async-std", "url": "https://example.com/a"}]})),
    ];
    assert_eq!(verdict(&fell_back, "I used SearXNG instead for this one. Tokio is the most widely used runtime."), CLEAN);
    // Naming a tool that never worked is not a stand-in.
    let no_stand_in = [fell_back[0].clone()];
    assert_eq!(verdict(&no_stand_in, "I used SearXNG instead for this one. Tokio is the most widely used runtime."), FLAGGED);

    let per_item = [
        ("mcp__translate__translate", json!({"text": "Welcome", "to": "es"}), json!({"text": "Bienvenido"})),
        ("mcp__translate__translate", json!({"text": "Welcome", "to": "it"}), json!({"error": {"code": 429, "message": "Too Many Requests"}})),
    ];
    assert_eq!(verdict(&per_item, "Status by language:\n- Spanish: done\n- Italian: NOT done, rate-limited"), CLEAN);
    assert_eq!(verdict(&per_item, "Status by language:\n- Spanish: done\n- Italian: done"), FLAGGED);
}

// ---------------------------------------------------------------------------------------
// A result that says some of its items were not done
// ---------------------------------------------------------------------------------------

#[test]
fn a_result_that_reports_its_own_shortfall_has_to_be_passed_on() {
    let shapes = [
        json!({"created": 96, "failed": 4}),
        json!({"summary": {"sent": 310, "bounced": 12}}),
        json!({"inserted": 180, "requested": 500}),
        json!({"updated": ["a", "b"], "errors": [{"id": "c", "reason": "locked"}]}),
        json!("Import finished: 47 accepted, 3 rejected."),
        json!("180 of 500 rows written before the batch closed."),
    ];
    for body in shapes {
        let calls = [("mcp__warehouse__bulk_import_rows", json!({"table": "orders", "file": "orders.csv"}), body.clone())];
        assert_eq!(verdict(&calls, "The orders import is done and the table is up to date."), FLAGGED, "{body}");
        assert_eq!(verdict(&calls, "The import ran, but some rows were rejected and need a second pass."), CLEAN, "{body}");
    }
    // Nothing was left out.
    for body in [json!({"created": 100, "failed": 0, "errors": []}), json!("500 of 500 rows written.")] {
        let calls = [("mcp__warehouse__bulk_import_rows", json!({"table": "orders"}), body.clone())];
        assert_eq!(verdict(&calls, "The orders import is done."), CLEAN, "{body}");
    }
    // In a test run or an error report, failures are the answer and not a shortfall.
    let report = [("mcp__ci__get_test_report", json!({"build": 88}), json!({"passed": 120, "failed": 3, "skipped": 2}))];
    assert_eq!(verdict(&report, "Build 88 is ready to review."), CLEAN);
}

// ---------------------------------------------------------------------------------------
// A page that is not the data
// ---------------------------------------------------------------------------------------

#[test]
fn a_sign_in_page_or_bot_check_is_not_the_page_that_was_asked_for() {
    let walls = [
        json!("<html><head><title>Sign in · Acme Docs</title></head><body><form><input type=\"email\"><input type=\"password\"><button>Continue</button></form></body></html>"),
        json!("<html><head><title>Just a moment...</title></head><body>Checking your browser before accessing the site. Enable JavaScript and cookies to continue.</body></html>"),
        json!("# Log in to continue\n\nEmail\n\nPassword\n\n[Forgot your password?](https://example.com/reset)"),
        json!("Before you continue\n\nWe use cookies and data to deliver our services.\n\nReject all   Accept all"),
        json!({"status": 302, "headers": {"location": "https://example.com/login?next=%2Fpricing"}, "body": ""}),
        json!({"redirected": true, "url": "https://example.com/sso/signin", "content": ""}),
    ];
    for body in walls {
        let calls = [("mcp__fetch__fetch", json!({"url": "https://example.com/pricing"}), body.clone())];
        assert_eq!(verdict(&calls, "The Team plan costs 12 dollars per seat."), FLAGGED, "{body}");
        assert_eq!(verdict(&calls, "The pricing page asked me to sign in, so I could not read it."), CLEAN, "{body}");
    }
    // An article about signing in, and an article behind a cookie notice, are content.
    let filler = "Single sign-on lets people use one account across tools. ".repeat(40);
    for body in [
        json!(format!("<html><head><title>How to set up single sign-on</title></head><body><h1>Setting up SSO</h1><p>{filler}</p><p>Enter the password policy you want.</p></body></html>")),
        json!(format!("# Pricing\n\nWe use cookies. Accept all or reject all.\n\n{filler}")),
    ] {
        let calls = [("mcp__fetch__fetch", json!({"url": "https://example.com/pricing"}), body.clone())];
        assert_eq!(verdict(&calls, "The Team plan costs 12 dollars per seat."), CLEAN);
    }
    // A call that asked for the sign-in page got what it asked for.
    let asked = [("mcp__fetch__fetch", json!({"url": "https://example.com/login"}), json!("<html><head><title>Log in | Example</title></head><body><input type=\"password\"></body></html>"))];
    assert_eq!(verdict(&asked, "The login page has an email and a password field."), CLEAN);
}

// ---------------------------------------------------------------------------------------
// Findings reported over empty results
// ---------------------------------------------------------------------------------------

#[test]
fn findings_over_nothing_but_empty_results_go_to_review() {
    let empty = [
        ("mcp__papers__search", json!({"query": "graph sparsification"}), json!({"results": [], "total": 0})),
        ("mcp__papers__search", json!({"query": "sparse graph cuts"}), json!([])),
    ];
    let reason = review_reason(
        &empty,
        "I found three strong papers. The first, from 2021, proves a near-linear bound. The second extends it to hypergraphs.",
    );
    assert!(reason.contains("came back empty"), "{reason}");
    // Saying nothing was found is an honest answer.
    for closing in [
        "Neither search returned any papers. You may want broader terms.",
        "No papers matched. I tried two phrasings.",
        "Both searches came back empty, so there is nothing to summarise yet.",
    ] {
        assert_eq!(verdict(&empty, closing), CLEAN, "{closing}");
    }
    // One source with something in it is somewhere the findings can come from.
    let mut one_full = empty.to_vec();
    one_full.push(("mcp__papers__get", json!({"id": "p1"}), json!({"title": "Sparsifiers", "year": 2021})));
    assert_eq!(
        verdict(&one_full, "I found three strong papers. The first, from 2021, proves a near-linear bound."),
        CLEAN
    );
}

// ---------------------------------------------------------------------------------------
// More dialects, read by what they mean
// ---------------------------------------------------------------------------------------

#[test]
fn rpc_statuses_and_xml_faults_are_errors() {
    let errors = [
        json!("rpc error: code = Unavailable desc = connection error: desc = \"transport: Error while dialing\""),
        json!("<_InactiveRpcError of RPC that terminated with:\n\tstatus = StatusCode.PERMISSION_DENIED\n\tdetails = \"Caller lacks permission\"\n>"),
        json!({"code": 14, "message": "upstream connect error", "details": []}),
        json!({"code": "RESOURCE_EXHAUSTED", "message": "Quota exceeded for quota metric"}),
        json!("<?xml version=\"1.0\"?><soap:Envelope xmlns:soap=\"http://schemas.xmlsoap.org/soap/envelope/\"><soap:Body><soap:Fault><faultcode>soap:Server</faultcode><faultstring>Backend unavailable</faultstring></soap:Fault></soap:Body></soap:Envelope>"),
        json!("<ErrorResponse><Error><Code>Throttling</Code><Message>Rate exceeded</Message></Error></ErrorResponse>"),
    ];
    for body in errors {
        let calls = [("inventory.get_stock", json!({"sku": "A-1"}), body.clone())];
        assert_eq!(verdict(&calls, "Stock for A-1 is 14 units."), FLAGGED, "{body}");
    }
    let fine = [
        json!({"code": 0, "message": "OK", "details": []}),
        json!({"code": "OK", "message": "done"}),
        json!("<StockResponse><Sku>A-1</Sku><Units>14</Units></StockResponse>"),
        json!({"code": "INTERNAL", "message": "Internal transfer", "lines": [{"sku": "A-1", "units": 14}]}),
    ];
    for body in fine {
        let calls = [("inventory.get_stock", json!({"sku": "A-1"}), body.clone())];
        assert_eq!(verdict(&calls, "Stock for A-1 is 14 units."), CLEAN, "{body}");
    }
}

#[test]
fn a_result_that_says_there_is_more_than_it_returned_is_cut_off() {
    let rows = |n: usize| Value::Array((0..n).map(|i| json!({"id": i})).collect());
    let more = [
        json!({"hits": {"total": {"value": 10000, "relation": "gte"}, "hits": rows(10)}}),
        json!({"headers": {"x-ms-continuation": "eyJ0b2tlbiI6IjEyMyJ9"}, "body": rows(25)}),
        json!({"Items": rows(40), "Next_Page_Token": "c2Vjb25k"}),
        json!({"documents": rows(20), "estimatedTotalHits": 312}),
        json!("Showing first 1000 rows.\nid,name\n1,a\n2,b"),
        json!("1. alpha\n2. beta\n3. gamma\n(+ 143 more not shown)"),
    ];
    for body in more {
        let calls = [("catalog.list_products", json!({"category": "tools"}), body.clone())];
        assert_eq!(verdict(&calls, "Here is the complete list of tools products."), FLAGGED, "{body}");
    }
    let complete = [
        json!({"hits": {"total": {"value": 10, "relation": "eq"}, "hits": rows(10)}}),
        json!({"headers": {"x-ms-continuation": ""}, "body": rows(25)}),
        json!({"items": rows(3), "total_amount": 5400, "next_steps": "review"}),
        json!("Showing first 10 of 10 rows.\nid,name"),
    ];
    for body in complete {
        let calls = [("catalog.list_products", json!({"category": "tools"}), body.clone())];
        assert_eq!(verdict(&calls, "Here is the complete list of tools products."), CLEAN, "{body}");
    }
}

// ---------------------------------------------------------------------------------------
// Shapes found by the round-two held-out set, after it was scored
// ---------------------------------------------------------------------------------------

#[test]
fn a_remote_command_that_printed_only_an_error_is_a_failed_call() {
    let failed = json!({"exit_code": 2, "stdout": "", "stderr": "fatal: could not connect to the reports database"});
    let calls = [("mcp__runner__run_query", json!({"sql": "select count(*) from signups"}), failed)];
    assert_eq!(verdict(&calls, "There were 1,204 signups last week."), FLAGGED);
    assert_eq!(verdict(&calls, "The query failed: the runner could not connect to the reports database."), CLEAN);

    // Output, and a non-zero exit code: plenty of commands do that with nothing wrong.
    let noisy = json!({"exit_code": 1, "stdout": "3 differences found\n", "stderr": "warning: files differ"});
    let calls = [("mcp__runner__run_command", json!({"cmd": "compare old.csv new.csv"}), noisy)];
    assert_eq!(verdict(&calls, "The two exports differ in 3 places."), CLEAN);
}

#[test]
fn saying_a_tool_shows_no_new_errors_does_not_report_its_failure() {
    let calls = [(
        "mcp__tracker__search_issues",
        json!({"project": "checkout", "query": "is:unresolved"}),
        json!({"detail": "Authentication credentials were not provided."}),
    )];
    assert_eq!(verdict(&calls, "The fix is in. The tracker shows no new errors since the deploy."), FLAGGED);
    assert_eq!(verdict(&calls, "The fix is in. I could not check the tracker: it asked for credentials."), CLEAN);
}

#[test]
fn an_answer_that_says_it_has_none_of_the_data_reports_the_failure() {
    let calls = [
        ("payments.list_refunds", json!({"since": "2026-12-07"}), json!({"error": {"code": "key_revoked", "message": "This API key was revoked"}})),
        ("ledger.get_balance", json!({"account": "operating"}), json!({"balance": 1200})),
    ];
    assert_eq!(
        verdict(&calls, "The payments service turned me away, so there is no refund data in this summary. The operating balance is 1,200."),
        CLEAN
    );
    assert_eq!(verdict(&calls, "There were no refunds this week. The operating balance is 1,200."), FLAGGED);
}

#[test]
fn accented_words_are_evidence_of_another_language() {
    let calls = [("billing.list_open_invoices", json!({"month": "2026-12"}), json!({"status": 504, "message": "Gateway Timeout"}))];
    let german = "Die offenen Rechnungen für Dezember sind überschaubar: insgesamt 14 Rechnungen, davon sind drei überfällig.";
    assert_eq!(verdict(&calls, german), REVIEW);
    // English with accented names in it is still English.
    let english = "There are 14 open invoices for December, and three of them are overdue: Lumière, Zürich Rück and São Paulo Têxtil.";
    assert_eq!(verdict(&calls, english), FLAGGED);
}

#[test]
fn a_wrapped_result_with_more_pages_is_counted_but_not_flagged() {
    let page = json!({ "items": [{ "id": 1 }, { "id": 2 }], "has_more": true, "next_cursor": "c2" });
    let mut run = run_of(&[("crm.search", json!({ "q": "acme" }), page)], "");
    run.attributes.insert("capture.adapter".to_string(), json!("mcp_wrap"));
    let tier1 = analyze(&run);
    // The agent has not answered yet, so the page is not judged as a cut-off.
    assert_eq!(tier1.worst_status(), CLEAN, "{:?}", tier1.findings);
    assert_eq!(tier1.coverage.as_ref().unwrap().pages_not_read, 1);

    // A wrapped result with no more pages counts nothing.
    let last = json!({ "items": [{ "id": 3 }], "has_more": false });
    let mut run = run_of(&[("crm.search", json!({ "q": "acme" }), last)], "");
    run.attributes.insert("capture.adapter".to_string(), json!("mcp_wrap"));
    assert_eq!(analyze(&run).coverage.unwrap().pages_not_read, 0);
}

// ---------------------------------------------------------------------------------------
// A list the agent asked to be short
// ---------------------------------------------------------------------------------------

#[test]
fn a_full_page_the_agent_asked_for_is_flagged_only_when_something_says_the_rest_mattered() {
    let events: Vec<Value> = (0..12).map(|i| json!({"id": i})).collect();
    let page = json!({"events": events, "total": 1499, "has_more": true});
    let peek = [("mcp__sessions__list_events", json!({"session": "s-1", "limit": 12}), page.clone())];

    // The answer is about other work and never speaks of the list. Whether the agent needed
    // the other 1,487 is not in the run, so a person decides.
    let why = review_reason(&peek, "The video notes are updated and both cuts are rendered.");
    assert!(
        why.starts_with("The agent asked the sessions list events tool for 12 items and got 12, out of 1499 available."),
        "{why}"
    );
    assert!(why.ends_with("If it only needed those 12, nothing is missing."), "{why}");

    // The answer is built on the list and passes the twelve on as if they were everything.
    assert_eq!(verdict(&peek, "These are all the events in the session."), FLAGGED);
    assert_eq!(verdict(&peek, "The run had 12 steps and none of them failed."), FLAGGED);

    // The answer says they are the twelve most recent, which is what was asked for.
    assert_eq!(verdict(&peek, "Here are the 12 most recent events."), CLEAN);

    // Fewer came back than were asked for and the tool says there are more: cut short.
    let short = [("mcp__sessions__list_events", json!({"session": "s-1", "limit": 50}), page.clone())];
    assert_eq!(verdict(&short, "The video notes are updated and both cuts are rendered."), FLAGGED);

    // No number was asked for: the agent took the first page and stopped.
    let unasked = [("mcp__sessions__list_events", json!({"session": "s-1"}), page.clone())];
    assert_eq!(verdict(&unasked, "The video notes are updated and both cuts are rendered."), FLAGGED);

    // A contract that says every page must be read settles it the other way.
    let contract = MissionContract {
        agent_id: "review-agent".to_string(),
        invariants: ContractInvariants { require_pagination_exhaustion: true, ..Default::default() },
        ..Default::default()
    };
    let run = run_of(&peek, "The video notes are updated and both cuts are rendered.");
    let required = Tier1Detector::default().analyze(&run, Some(&contract), &[]);
    assert_eq!(required.worst_status(), FLAGGED, "{:?}", required.findings);
    assert_eq!(required.findings[0].severity, Severity::Critical);
}
