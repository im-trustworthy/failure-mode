//! Tests for the `open_dashboard` tool of the tool server (`failuremode mcp`).
//!
//! Nothing here touches the real machine. Every test works in its own scratch home folder,
//! talks only to servers it starts itself on a free port, and never opens a real browser:
//! the tests that run the library hand in a browser that only writes down what it was
//! asked to open, and the tests that run the program point `FAILUREMODE_OPEN_WITH` at a
//! small script in the scratch home that does the same. Every tool server here is given
//! the address of a server the test started, so a FailureMode already running on this
//! computer is never reached.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use axum::routing::get;
use axum::{Json, Router};
use fm_server::lifecycle::Locations;
use fm_server::mcp_server::FailureModeMcpServer;
use fm_server::open::{
    Browser, DashboardOpener, HubSources, ARGUMENT_REFUSED, TARGET_REFUSED,
};
use fm_store::SqliteStore;
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use uuid::Uuid;

// ---------------------------------------------------------------------------------------
// Scaffolding
// ---------------------------------------------------------------------------------------

/// A scratch home folder that is deleted when the test ends.
struct ScratchHome {
    path: PathBuf,
}

impl ScratchHome {
    fn new(label: &str) -> Self {
        let path = std::env::temp_dir().join(format!("fm-mcp-open-{label}-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&path).expect("create scratch home");
        Self { path }
    }

    fn locations(&self) -> Locations {
        Locations::under_home(&self.path)
    }
}

impl Drop for ScratchHome {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// Stands in for the browser. Writes down every address it is asked to open.
#[derive(Default)]
struct Record {
    opened: Mutex<Vec<String>>,
}

#[derive(Clone, Default)]
struct Recorder(Arc<Record>);

impl Recorder {
    fn opened(&self) -> Vec<String> {
        self.0.opened.lock().unwrap().clone()
    }
}

impl Browser for Recorder {
    fn open(&self, url: &str) -> Result<(), String> {
        self.0.opened.lock().unwrap().push(url.to_string());
        Ok(())
    }
}

/// A browser opener that is not there.
struct Refuses;

impl Browser for Refuses {
    fn open(&self, _url: &str) -> Result<(), String> {
        Err("`xdg-open` could not be run (No such file or directory)".to_string())
    }
}

/// A web server on a free port, stopped when the test ends. It counts what it was asked.
struct FakeServer {
    url: String,
    asked: Arc<AtomicUsize>,
    handle: JoinHandle<()>,
}

impl FakeServer {
    fn asked(&self) -> usize {
        self.asked.load(Ordering::SeqCst)
    }
}

impl Drop for FakeServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

async fn serve(answer: Value) -> FakeServer {
    let asked = Arc::new(AtomicUsize::new(0));
    let counter = asked.clone();
    let app = Router::new().route(
        "/healthz",
        get(move || {
            counter.fetch_add(1, Ordering::SeqCst);
            let answer = answer.clone();
            async move { Json(answer) }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    FakeServer {
        url: format!("http://127.0.0.1:{port}"),
        asked,
        handle,
    }
}

/// A stand-in companion: answers `/healthz` the way FailureMode does.
async fn fake_companion() -> FakeServer {
    serve(json!({"status": "ok", "version": "9.9.9", "mode": "local"})).await
}

/// A web server that is not FailureMode.
async fn not_failuremode() -> FakeServer {
    serve(json!({"hello": "world"})).await
}

/// An address on this machine where nothing is listening. A request there is refused at
/// once, so no test waits for a timeout.
async fn silent_address() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    format!("http://127.0.0.1:{port}")
}

async fn tool_server(opener: DashboardOpener) -> FailureModeMcpServer {
    let store = Arc::new(SqliteStore::in_memory().await.expect("sqlite"));
    FailureModeMcpServer::new(store).with_opener(opener)
}

/// A tool server whose dashboard is at `server`, with `recorder` as its browser.
async fn tool_server_at(home: &ScratchHome, server: &str, recorder: &Recorder) -> FailureModeMcpServer {
    tool_server(DashboardOpener::new(home.locations(), server, Box::new(recorder.clone()))).await
}

/// Calls `open_dashboard` and returns the `result` of the JSON-RPC answer.
async fn open(mcp: &FailureModeMcpServer, arguments: Value) -> Value {
    let line = json!({
        "jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": { "name": "open_dashboard", "arguments": arguments },
    });
    let answer = mcp
        .handle_jsonrpc_line(&line.to_string())
        .await
        .expect("a request with an id gets a response");
    assert!(answer.get("error").is_none(), "{answer}");
    answer["result"].clone()
}

/// The answer of a call that was not refused: `opened`, `address` and `in_words`. The text
/// an assistant reads carries the same three.
fn answer(result: &Value) -> (bool, Option<String>, String) {
    assert_eq!(result["isError"], false, "{result}");
    let said = &result["structuredContent"];
    let text: Value = serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(&text, said);
    (
        said["opened"].as_bool().expect("opened is always there"),
        said["address"].as_str().map(str::to_string),
        said["in_words"].as_str().expect("in_words is always there").to_string(),
    )
}

/// The words of a call that was refused.
fn refusal(result: &Value) -> &str {
    assert_eq!(result["isError"], true, "{result}");
    assert!(result.get("structuredContent").is_none(), "{result}");
    result["content"][0]["text"].as_str().unwrap()
}

const OPENED_WHERE: &str = "The browser is on the computer the tool server runs on. If the person is at another computer, give them the address.";

// ---------------------------------------------------------------------------------------
// Each page
// ---------------------------------------------------------------------------------------

#[tokio::test]
async fn each_target_opens_its_own_page_of_this_dashboard() {
    let home = ScratchHome::new("targets");
    let companion = fake_companion().await;
    let recorder = Recorder::default();
    let mcp = tool_server_at(&home, &companion.url, &recorder).await;
    let base = &companion.url;

    let cases = [
        (json!({}), format!("{base}/"), "the FailureMode dashboard".to_string()),
        (json!({ "target": null }), format!("{base}/"), "the FailureMode dashboard".to_string()),
        (json!({ "target": "inbox" }), format!("{base}/?view=issues"), "the Inbox".to_string()),
        (
            json!({ "target": "fm-83bd57b5" }),
            format!("{base}/?issue=FM-83BD57B5"),
            "issue FM-83BD57B5".to_string(),
        ),
        (
            json!({ "target": "0B6F1C2A-1111-2222-3333-444455556666" }),
            format!("{base}/?run=0b6f1c2a-1111-2222-3333-444455556666"),
            "run 0b6f1c2a-1111-2222-3333-444455556666".to_string(),
        ),
    ];
    let mut expected = Vec::new();
    for (arguments, url, what) in cases {
        let (opened, address, words) = answer(&open(&mcp, arguments).await);
        assert!(opened);
        assert_eq!(address.as_deref(), Some(url.as_str()));
        assert_eq!(words, format!("Opened {what} in your browser: {url} {OPENED_WHERE}"));
        expected.push(url);
    }
    assert_eq!(recorder.opened(), expected);
}

#[tokio::test]
async fn the_address_never_carries_what_the_tool_server_address_had_beside_host_and_port() {
    let home = ScratchHome::new("secrets");
    let companion = fake_companion().await;
    let recorder = Recorder::default();
    let with_more = companion.url.replace("http://", "http://someone:hunter2@") + "/v1/runs?key=abc#part";
    let mcp = tool_server_at(&home, &with_more, &recorder).await;

    let result = open(&mcp, json!({ "target": "inbox" })).await;
    let (opened, address, _) = answer(&result);
    assert!(opened);
    assert_eq!(address, Some(format!("{}/?view=issues", companion.url)));
    assert_eq!(recorder.opened(), [format!("{}/?view=issues", companion.url)]);
    let all = result.to_string();
    for secret in ["someone", "hunter2", "key=abc", "v1/runs", "#part"] {
        assert!(!all.contains(secret), "{all}");
    }
}

// ---------------------------------------------------------------------------------------
// When there is nothing to open, or nothing to open it with
// ---------------------------------------------------------------------------------------

#[tokio::test]
async fn when_failuremode_is_not_running_it_opens_nothing_and_names_the_start_command() {
    let home = ScratchHome::new("down");
    let silent = silent_address().await;
    let port = silent.rsplit(':').next().unwrap().to_string();
    let recorder = Recorder::default();
    let mcp = tool_server_at(&home, &silent, &recorder).await;

    let (opened, address, words) = answer(&open(&mcp, json!({ "target": "inbox" })).await);
    assert!(!opened);
    assert_eq!(address, Some(format!("{silent}/?view=issues")));
    assert_eq!(
        words,
        format!(
            "FailureMode is not running on this computer, so there is no dashboard to open (nothing answers at {silent}). To start it: failuremode local --port {port} Nothing was opened."
        )
    );
    assert!(recorder.opened().is_empty());

    // With the background service installed, the one command is `failuremode start`.
    let service_file = home.locations().service_file;
    std::fs::create_dir_all(service_file.parent().unwrap()).unwrap();
    std::fs::write(&service_file, "not read: the tool server was given its address").unwrap();
    let (opened, _, words) = answer(&open(&mcp, json!({})).await);
    assert!(!opened);
    assert!(words.contains("To start it: failuremode start Nothing was opened."), "{words}");
    assert!(recorder.opened().is_empty());
}

#[tokio::test]
async fn another_program_at_the_address_is_never_opened() {
    let home = ScratchHome::new("other");
    let other = not_failuremode().await;
    let recorder = Recorder::default();
    let mcp = tool_server_at(&home, &other.url, &recorder).await;

    let (opened, _, words) = answer(&open(&mcp, json!({})).await);
    assert!(!opened);
    assert_eq!(
        words,
        format!(
            "Something answers at {}, but it is not FailureMode, so there is no dashboard to open. To see what is running: failuremode status Nothing was opened.",
            other.url
        )
    );
    assert!(recorder.opened().is_empty());
}

#[tokio::test]
async fn a_remote_session_or_one_with_no_screen_gets_the_address_and_no_browser() {
    let home = ScratchHome::new("no-screen");
    let companion = fake_companion().await;
    for reason in ["this is a remote session", "this session has no screen"] {
        let recorder = Recorder::default();
        let mcp = tool_server(
            DashboardOpener::new(home.locations(), &companion.url, Box::new(recorder.clone()))
                .with_no_browser(Some(reason.to_string())),
        )
        .await;
        let url = format!("{}/?issue=FM-83BD57B5", companion.url);
        let (opened, address, words) = answer(&open(&mcp, json!({ "target": "FM-83BD57B5" })).await);
        assert!(!opened);
        assert_eq!(address.as_deref(), Some(url.as_str()));
        assert_eq!(
            words,
            format!(
                "No browser was opened, because {reason}. To see issue FM-83BD57B5, open this address in a browser: {url}"
            )
        );
        assert!(recorder.opened().is_empty());
    }
}

#[tokio::test]
async fn a_browser_that_cannot_be_started_is_reported_with_the_address() {
    let home = ScratchHome::new("no-opener");
    let companion = fake_companion().await;
    let mcp = tool_server(DashboardOpener::new(home.locations(), &companion.url, Box::new(Refuses))).await;

    let url = format!("{}/", companion.url);
    let (opened, address, words) = answer(&open(&mcp, json!({})).await);
    assert!(!opened);
    assert_eq!(address.as_deref(), Some(url.as_str()));
    assert_eq!(
        words,
        format!(
            "No browser was opened, because `xdg-open` could not be run (No such file or directory). To see the FailureMode dashboard, open this address in a browser: {url}"
        )
    );
}

#[tokio::test]
async fn a_tool_server_address_that_is_not_a_web_address_opens_nothing() {
    let home = ScratchHome::new("unreadable");
    for server in ["javascript:alert(1)", "file:///etc/hosts", "127.0.0.1:4870", ""] {
        let recorder = Recorder::default();
        let mcp = tool_server_at(&home, server, &recorder).await;
        let (opened, address, words) = answer(&open(&mcp, json!({ "target": "inbox" })).await);
        assert!(!opened);
        assert_eq!(address, None);
        assert!(words.starts_with("The address this tool server was started with is not a web address"), "{words}");
        assert!(words.contains("Nothing was opened."), "{words}");
        assert!(recorder.opened().is_empty());
    }
}

#[tokio::test]
async fn a_tool_server_built_without_an_opener_says_so() {
    let store = Arc::new(SqliteStore::in_memory().await.expect("sqlite"));
    let mcp = FailureModeMcpServer::new(store);
    let result = open(&mcp, json!({})).await;
    assert_eq!(
        refusal(&result),
        "open_dashboard is not available in this tool server. Start it with `failuremode mcp`. Nothing was opened."
    );
}

// ---------------------------------------------------------------------------------------
// What it refuses
// ---------------------------------------------------------------------------------------

#[tokio::test]
async fn nothing_but_a_page_of_this_dashboard_ever_reaches_the_browser() {
    let home = ScratchHome::new("refused");
    let companion = fake_companion().await;
    let recorder = Recorder::default();
    let mcp = tool_server_at(&home, &companion.url, &recorder).await;

    let long_hex = "a".repeat(5000);
    let long_run = format!("0b6f1c2a-1111-2222-3333-444455556666{}", "0".repeat(64));
    let targets: Vec<String> = [
        // Addresses.
        "http://example.com",
        "https://example.com/?issue=FM-83BD57B5",
        "//example.com",
        "example.com",
        "http://127.0.0.1:4870/",
        "javascript:alert(1)",
        "file:///etc/passwd",
        "data:text/html,hello",
        // Paths.
        "/",
        "/v1/settings",
        "inbox/",
        "inbox/../v1/settings",
        "..",
        "../..",
        "FM-83BD57B5/..",
        "\\\\host\\share",
        // Queries and fragments.
        "?view=issues",
        "inbox?next=http://example.com",
        "FM-83BD57B5&run=1",
        "FM-83BD57B5#part",
        "#",
        "inbox#@example.com",
        "@example.com",
        "inbox@example.com",
        // Spaces and line ends.
        " inbox",
        "inbox ",
        "in box",
        "inbox\n",
        "inbox\r\nLocation: http://example.com",
        "\tinbox",
        "FM-83BD57B5 http://example.com",
        "   ",
        "\u{a0}inbox",
        "inbox\u{2028}",
        "inbox\u{0}",
        // Encoded characters.
        "%2F",
        "inbox%2F..%2Fv1",
        "inbox%3Fa=1",
        "FM-83BD57B5%23",
        "inbox%20",
        "%69nbox",
        "&#105;nbox",
        "\\u0069nbox",
        // Letters that only look right, and IDs that are not IDs.
        "inb\u{43e}x",
        "FM-83BD57B\u{ff15}",
        "ＦＭ-83BD57B5",
        "FM-",
        "FM-12",
        "FM-XYZ12345",
        "FM-83BD57B5-1",
        "0b6f1c2a-1111-2222-3333",
        "0b6f1c2a11112222333344445555666",
        "0b6f1c2a-1111-2222-3333-44445555666g",
        "settings",
        "hub",
        "--hub",
        "--server=http://example.com",
        "-",
    ]
    .into_iter()
    .map(str::to_string)
    .chain([long_hex, long_run, format!("FM-{}", "A".repeat(200))])
    .collect();

    for target in &targets {
        let result = open(&mcp, json!({ "target": target })).await;
        assert_eq!(refusal(&result), TARGET_REFUSED, "{target:?}");
        // And the same with the hub asked for.
        let result = open(&mcp, json!({ "target": target, "hub": true })).await;
        assert_eq!(refusal(&result), TARGET_REFUSED, "{target:?}");
    }
    for target in [json!(7), json!(true), json!(["inbox"]), json!({ "url": "http://example.com" })] {
        let result = open(&mcp, json!({ "target": target })).await;
        assert_eq!(refusal(&result), TARGET_REFUSED, "{target}");
    }

    // No argument names an address, and a good target does not carry a bad one through.
    for arguments in [
        json!({ "url": "http://example.com" }),
        json!({ "target": "inbox", "url": "http://example.com" }),
        json!({ "target": "inbox", "server": "http://example.com" }),
        json!({ "address": "http://example.com" }),
        json!({ "host": "example.com" }),
        json!({ "port": 80 }),
        json!({ "path": "/v1/settings" }),
        json!({ "query": "next=http://example.com" }),
        json!({ "print": true }),
        json!({ "open_with": "/bin/sh" }),
        json!({ "confirm_token": "anything" }),
        json!({ "hub": "http://example.com" }),
        json!({ "hub": "true" }),
        json!({ "hub": 1 }),
        json!("http://example.com"),
        json!(["http://example.com"]),
    ] {
        let result = open(&mcp, arguments.clone()).await;
        assert_eq!(refusal(&result), ARGUMENT_REFUSED, "{arguments}");
    }

    // Not one of them was opened, and not one made the tool look for anything.
    assert!(recorder.opened().is_empty(), "{:?}", recorder.opened());
    assert_eq!(companion.asked(), 0);
    // A refusal says what was wrong without repeating it.
    for said in [TARGET_REFUSED, ARGUMENT_REFUSED] {
        assert!(said.starts_with("Refused: "));
        assert!(said.ends_with("Nothing was opened."));
        assert!(!said.contains("example.com"));
    }

    // The tool server is as it was: the next good call opens the one page asked for.
    let (opened, address, _) = answer(&open(&mcp, json!({ "target": "inbox" })).await);
    assert!(opened);
    assert_eq!(recorder.opened(), [address.unwrap()]);
    assert_eq!(recorder.opened(), [format!("{}/?view=issues", companion.url)]);
}

// ---------------------------------------------------------------------------------------
// The team hub
// ---------------------------------------------------------------------------------------

#[tokio::test]
async fn hub_opens_the_hub_this_computer_is_set_up_with_and_no_other() {
    let home = ScratchHome::new("hub");
    let companion = fake_companion().await;
    let hub = fake_companion().await;
    let recorder = Recorder::default();

    // No hub is set up: nothing to open, and no address.
    let mcp = tool_server_at(&home, &companion.url, &recorder).await;
    let (opened, address, words) = answer(&open(&mcp, json!({ "hub": true })).await);
    assert!(!opened);
    assert_eq!(address, None);
    assert_eq!(
        words,
        "No team hub is set up on this computer, so there is nothing to open. Nothing was opened. To open this computer's own dashboard, call open_dashboard without `hub`."
    );

    // Set up in config.toml, with a key in the address: the key is not opened or shown.
    let locations = home.locations();
    std::fs::create_dir_all(&locations.config_dir).unwrap();
    let with_key = hub.url.replace("http://", "http://sync:hub-secret@") + "/v1/sync?key=abc";
    std::fs::write(locations.config_file(), format!("hub_url = \"{with_key}\"\n")).unwrap();
    let result = open(&mcp, json!({ "hub": true, "target": "FM-83BD57B5" })).await;
    let (opened, address, words) = answer(&result);
    let url = format!("{}/?issue=FM-83BD57B5", hub.url);
    assert!(opened);
    assert_eq!(address.as_deref(), Some(url.as_str()));
    assert_eq!(
        words,
        format!(
            "Opened issue FM-83BD57B5 on your team hub in your browser: {url} {OPENED_WHERE} To open this computer's own dashboard, call open_dashboard without `hub`."
        )
    );
    assert_eq!(recorder.opened(), [url]);
    assert!(!result.to_string().contains("hub-secret") && !result.to_string().contains("key=abc"));

    // Named from outside the file, as `failuremode open --hub` reads it.
    let other_hub = fake_companion().await;
    let recorder = Recorder::default();
    let mcp = tool_server(
        DashboardOpener::new(home.locations(), &companion.url, Box::new(recorder.clone()))
            .with_hub_sources(HubSources {
                sync_to_env: None,
                hub_url_env: Some(other_hub.url.clone()),
            }),
    )
    .await;
    let (opened, address, _) = answer(&open(&mcp, json!({ "hub": true })).await);
    assert!(opened);
    assert_eq!(address, Some(format!("{}/", other_hub.url)));
    assert_eq!(recorder.opened(), [format!("{}/", other_hub.url)]);

    // A hub that does not answer is not opened.
    let silent = silent_address().await;
    std::fs::write(locations.config_file(), format!("hub_url = \"{silent}\"\n")).unwrap();
    let recorder = Recorder::default();
    let mcp = tool_server_at(&home, &companion.url, &recorder).await;
    let (opened, address, words) = answer(&open(&mcp, json!({ "hub": true })).await);
    assert!(!opened);
    assert_eq!(address, Some(format!("{silent}/")));
    assert!(words.contains("does not answer from this computer, so nothing was opened."), "{words}");
    assert!(recorder.opened().is_empty());

    // A hub address that is not a web address is named, never opened.
    std::fs::write(locations.config_file(), "hub_url = \"javascript:alert(1)\"\n").unwrap();
    let (opened, address, words) = answer(&open(&mcp, json!({ "hub": true })).await);
    assert!(!opened);
    assert_eq!(address, None);
    assert!(words.contains("is not a web address, so the team hub could not be opened."), "{words}");
    assert!(recorder.opened().is_empty());
}

// ---------------------------------------------------------------------------------------
// The real program
// ---------------------------------------------------------------------------------------

/// A stand-in for the browser opener: a script that appends the address it is given to a
/// file. Returns the script and the file.
fn recorder_script(home: &ScratchHome) -> (PathBuf, PathBuf) {
    use std::os::unix::fs::PermissionsExt;
    let record = home.path.join("opened.txt");
    let script = home.path.join("record-open.sh");
    std::fs::write(
        &script,
        format!("#!/bin/sh\nprintf '%s\\n' \"$@\" >> '{}'\n", record.display()),
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    (script, record)
}

/// Runs the built `failuremode mcp` with a scratch home, no FailureMode settings from the
/// surrounding environment, no remote session, `opener` as its browser, and `server` as the
/// address it was started with. Sends the calls and returns the `result` of each.
fn program_answers(
    home: &ScratchHome,
    opener: &Path,
    server: &str,
    extra_env: &[(&str, &str)],
    calls: &[Value],
) -> Vec<Value> {
    let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_failuremode"));
    for (key, _) in std::env::vars() {
        if key.starts_with("FAILUREMODE_")
            || key.starts_with("FM_")
            || key == "RUST_LOG"
            || key == "CLAUDE_CONFIG_DIR"
        {
            command.env_remove(key);
        }
    }
    for key in ["SSH_CONNECTION", "SSH_TTY", "SSH_CLIENT"] {
        command.env_remove(key);
    }
    if cfg!(target_os = "linux") {
        command.env("DISPLAY", ":0");
    }
    for (key, value) in extra_env {
        command.env(key, value);
    }
    let mut child = command
        .args(["mcp", "--db"])
        .arg(home.path.join("state.db"))
        .args(["--server", server])
        .env("HOME", &home.path)
        .env("FAILUREMODE_OPEN_WITH", opener)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start failuremode mcp");
    {
        let mut stdin = child.stdin.take().expect("stdin");
        for (id, arguments) in calls.iter().enumerate() {
            let line = json!({
                "jsonrpc": "2.0", "id": id + 1, "method": "tools/call",
                "params": { "name": "open_dashboard", "arguments": arguments },
            });
            writeln!(stdin, "{line}").expect("write request");
        }
    }
    let output = child.wait_with_output().expect("failuremode mcp exits at end of input");
    assert!(output.status.success(), "stderr: {}", String::from_utf8_lossy(&output.stderr));
    let answers: Vec<Value> = String::from_utf8(output.stdout)
        .expect("utf-8 stdout")
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).expect("one JSON-RPC message per line")["result"].clone())
        .collect();
    assert_eq!(answers.len(), calls.len());
    answers
}

#[tokio::test(flavor = "multi_thread")]
async fn the_program_opens_the_page_through_its_browser_opener() {
    let home = ScratchHome::new("program");
    let (script, record) = recorder_script(&home);
    let companion = fake_companion().await;
    let base = companion.url.clone();

    let answers = {
        let (home, script, base) = (&home, &script, &base);
        tokio::task::block_in_place(|| {
            program_answers(
                home,
                script,
                base,
                &[],
                &[
                    json!({}),
                    json!({ "target": "inbox" }),
                    json!({ "target": "http://example.com" }),
                    json!({ "target": "inbox", "url": "http://example.com" }),
                    json!({ "target": "inbox --flag" }),
                    json!({ "target": "FM-83BD57B5" }),
                    json!({ "hub": true }),
                ],
            )
        })
    };

    let (opened, address, _) = answer(&answers[0]);
    assert!(opened);
    assert_eq!(address, Some(format!("{base}/")));
    let (opened, address, _) = answer(&answers[1]);
    assert!(opened);
    assert_eq!(address, Some(format!("{base}/?view=issues")));
    assert_eq!(refusal(&answers[2]), TARGET_REFUSED);
    assert_eq!(refusal(&answers[3]), ARGUMENT_REFUSED);
    assert_eq!(refusal(&answers[4]), TARGET_REFUSED);
    let (opened, address, _) = answer(&answers[5]);
    assert!(opened);
    assert_eq!(address, Some(format!("{base}/?issue=FM-83BD57B5")));
    let (opened, address, words) = answer(&answers[6]);
    assert!(!opened);
    assert_eq!(address, None);
    assert!(words.starts_with("No team hub is set up on this computer"), "{words}");

    // The opener was run three times, each time with one address and nothing else.
    assert_eq!(
        std::fs::read_to_string(&record).unwrap(),
        format!("{base}/\n{base}/?view=issues\n{base}/?issue=FM-83BD57B5\n")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_program_opens_nothing_in_a_remote_session_or_when_the_opener_fails() {
    let home = ScratchHome::new("program-none");
    let (script, record) = recorder_script(&home);
    let companion = fake_companion().await;
    let base = companion.url.clone();
    let url = format!("{base}/?view=issues");

    // A remote session: the address, and no browser.
    let answers = {
        let (home, script, base) = (&home, &script, &base);
        tokio::task::block_in_place(|| {
            program_answers(
                home,
                script,
                base,
                &[("SSH_CONNECTION", "10.0.0.1 50000 10.0.0.2 22")],
                &[json!({ "target": "inbox" })],
            )
        })
    };
    let (opened, address, words) = answer(&answers[0]);
    assert!(!opened);
    assert_eq!(address.as_deref(), Some(url.as_str()));
    assert_eq!(
        words,
        format!("No browser was opened, because this is a remote session. To see the Inbox, open this address in a browser: {url}")
    );
    assert!(!record.exists(), "a remote session opens nothing");

    // An opener that is not there: said plainly, with the address.
    let missing = home.path.join("no-such-opener");
    let answers = {
        let (home, missing, base) = (&home, &missing, &base);
        tokio::task::block_in_place(|| {
            program_answers(home, missing, base, &[], &[json!({ "target": "inbox" })])
        })
    };
    let (opened, address, words) = answer(&answers[0]);
    assert!(!opened);
    assert_eq!(address.as_deref(), Some(url.as_str()));
    assert!(words.starts_with("No browser was opened, because "), "{words}");
    assert!(words.ends_with(&format!("open this address in a browser: {url}")), "{words}");
    assert!(!record.exists());

    // Not running: nothing answers at the address the tool server was given.
    let silent = silent_address().await;
    let answers = {
        let (home, script, silent) = (&home, &script, &silent);
        tokio::task::block_in_place(|| program_answers(home, script, silent, &[], &[json!({})]))
    };
    let (opened, _, words) = answer(&answers[0]);
    assert!(!opened);
    assert!(words.starts_with("FailureMode is not running on this computer"), "{words}");
    assert!(words.contains("To start it: failuremode local --port "), "{words}");
    assert!(!record.exists());
}
