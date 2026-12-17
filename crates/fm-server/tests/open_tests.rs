//! Tests for `failuremode open` and `failuremode local --open`.
//!
//! Nothing here touches the real machine. Every test works in its own scratch home folder,
//! talks only to servers it starts itself on a free port, and never opens a real browser:
//! the tests that run the library hand in a browser that only writes down what it was
//! asked to open, and the tests that run the program point `FAILUREMODE_OPEN_WITH` at a
//! small script in the scratch home that does the same. No test lets `open` look at the
//! default address, so a FailureMode already running on this computer is never reached.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Mutex;

use axum::routing::get;
use axum::{Json, Router};
use fm_server::daemon::{render_launchd_plist, render_systemd_unit, DaemonInstallSpec};
use fm_server::lifecycle::Locations;
use fm_server::open::{open_dashboard, Browser, HubSources, OpenOutcome, OpenRequest, Target};
use serde_json::json;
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
        let path = std::env::temp_dir().join(format!("fm-open-{label}-{}", Uuid::new_v4()));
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
struct Recorder {
    opened: Mutex<Vec<String>>,
}

impl Recorder {
    fn opened(&self) -> Vec<String> {
        self.opened.lock().unwrap().clone()
    }
}

impl Browser for Recorder {
    fn open(&self, url: &str) -> Result<(), String> {
        self.opened.lock().unwrap().push(url.to_string());
        Ok(())
    }
}

/// A web server on a free port, stopped when the test ends.
struct FakeServer {
    url: String,
    port: u16,
    handle: JoinHandle<()>,
}

impl Drop for FakeServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

async fn serve(app: Router) -> FakeServer {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    FakeServer {
        url: format!("http://127.0.0.1:{port}"),
        port,
        handle,
    }
}

/// A stand-in companion: answers `/healthz` the way FailureMode does.
async fn fake_companion() -> FakeServer {
    serve(Router::new().route(
        "/healthz",
        get(|| async { Json(json!({"status": "ok", "version": "9.9.9", "mode": "local"})) }),
    ))
    .await
}

/// A web server that is not FailureMode.
async fn not_failuremode() -> FakeServer {
    serve(Router::new().route("/healthz", get(|| async { "hello" }))).await
}

/// An address on this machine where nothing is listening. A request there is refused at
/// once, so no test waits for a timeout.
async fn silent_address() -> (String, u16) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    (format!("http://127.0.0.1:{port}"), port)
}

fn request<'a>(locations: &'a Locations, target: Target, server: Option<&'a str>) -> OpenRequest<'a> {
    OpenRequest {
        locations,
        target,
        hub: false,
        print_only: false,
        server,
        hub_sources: HubSources::default(),
        no_browser: None,
    }
}

fn hub_request(locations: &Locations, sources: HubSources) -> OpenRequest<'_> {
    OpenRequest {
        hub: true,
        hub_sources: sources,
        ..request(locations, Target::Home, None)
    }
}

/// Writes the service file `failuremode install` would write, listening on `port`.
fn write_service_file(locations: &Locations, home: &Path, port: u16) {
    let spec = DaemonInstallSpec {
        binary_path: "/usr/local/bin/failuremode".to_string(),
        host: "127.0.0.1".to_string(),
        port,
        db_path: home.join("state.db").display().to_string(),
        department: "local".to_string(),
        sync_to: None,
        retention_days: 14,
        max_db_mb: 500,
        log_dir: home.join("logs"),
    };
    let content = if cfg!(target_os = "macos") {
        render_launchd_plist(&spec)
    } else {
        render_systemd_unit(&spec)
    };
    std::fs::create_dir_all(locations.service_file.parent().unwrap()).unwrap();
    std::fs::write(&locations.service_file, content).unwrap();
}

// ---------------------------------------------------------------------------------------
// This computer's dashboard
// ---------------------------------------------------------------------------------------

#[tokio::test]
async fn a_running_companion_is_opened_on_the_page_asked_for() {
    let home = ScratchHome::new("running");
    let locations = home.locations();
    let companion = fake_companion().await;
    let base = companion.url.as_str();

    let cases = [
        (Target::parse(None).unwrap(), format!("{base}/"), "the FailureMode dashboard".to_string()),
        (Target::parse(Some("inbox")).unwrap(), format!("{base}/?view=issues"), "the Inbox".to_string()),
        (
            Target::parse(Some("fm-83bd57b5")).unwrap(),
            format!("{base}/?issue=FM-83BD57B5"),
            "issue FM-83BD57B5".to_string(),
        ),
        (
            Target::parse(Some("0B6F1C2A-1111-2222-3333-444455556666")).unwrap(),
            format!("{base}/?run=0b6f1c2a-1111-2222-3333-444455556666"),
            "run 0b6f1c2a-1111-2222-3333-444455556666".to_string(),
        ),
    ];
    for (target, url, what) in cases {
        let browser = Recorder::default();
        // A trailing slash on the given address makes no difference.
        let server = format!("{base}/");
        let outcome = open_dashboard(request(&locations, target, Some(&server)), &browser).await;
        assert_eq!(browser.opened(), std::slice::from_ref(&url));
        assert_eq!(
            outcome,
            OpenOutcome {
                ok: true,
                url: Some(url.clone()),
                opened: true,
                stdout: vec![format!("Opened {what} in your browser: {url}")],
                stderr: Vec::new(),
            }
        );
    }
}

#[tokio::test]
async fn nothing_running_opens_nothing_and_gives_one_way_to_start_it() {
    let home = ScratchHome::new("not-running");
    let locations = home.locations();
    let (silent, port) = silent_address().await;

    // No background service installed: the way to start it is in a terminal, on that port.
    let browser = Recorder::default();
    let outcome = open_dashboard(request(&locations, Target::Home, Some(&silent)), &browser).await;
    assert!(browser.opened().is_empty());
    assert!(!outcome.ok && !outcome.opened);
    assert!(outcome.stdout.is_empty(), "{outcome:?}");
    assert_eq!(
        outcome.stderr,
        [
            format!(
                "FailureMode is not running on this computer, so there is no dashboard to open (nothing answers at {silent})."
            ),
            format!("To start it: failuremode local --port {port}"),
        ]
    );

    // A background service is installed: the way to start it is to start the service.
    write_service_file(&locations, &home.path, port);
    let outcome = open_dashboard(request(&locations, Target::Inbox, Some(&silent)), &browser).await;
    assert!(browser.opened().is_empty());
    assert!(!outcome.ok && !outcome.opened);
    assert_eq!(outcome.stderr.len(), 2, "{outcome:?}");
    assert!(outcome.stderr[0].contains("FailureMode is not running"), "{outcome:?}");
    assert_eq!(outcome.stderr[1], "To start it: failuremode start");
    let starts = outcome.stderr.iter().filter(|line| line.contains("failuremode ")).count();
    assert_eq!(starts, 1, "exactly one start command: {outcome:?}");
}

#[tokio::test]
async fn something_that_is_not_failuremode_is_not_opened() {
    let home = ScratchHome::new("not-fm");
    let locations = home.locations();
    let other = not_failuremode().await;

    let browser = Recorder::default();
    let outcome = open_dashboard(request(&locations, Target::Home, Some(&other.url)), &browser).await;
    assert!(browser.opened().is_empty());
    assert!(!outcome.ok && !outcome.opened);
    assert_eq!(
        outcome.stderr[0],
        format!(
            "Something answers at {}, but it is not FailureMode, so there is no dashboard to open.",
            other.url
        )
    );
    // Starting FailureMode on a port another program holds would fail, so it is not offered.
    assert_eq!(outcome.stderr[1], "To see what is running: failuremode status");
}

#[tokio::test]
async fn print_puts_only_the_address_on_stdout_and_never_opens_a_browser() {
    let home = ScratchHome::new("print");
    let locations = home.locations();
    let companion = fake_companion().await;

    let browser = Recorder::default();
    let outcome = open_dashboard(
        OpenRequest {
            print_only: true,
            ..request(&locations, Target::Inbox, Some(&companion.url))
        },
        &browser,
    )
    .await;
    assert!(browser.opened().is_empty());
    assert!(outcome.ok && !outcome.opened);
    assert_eq!(outcome.stdout, [format!("{}/?view=issues", companion.url)]);
    assert!(outcome.stderr.is_empty(), "{outcome:?}");

    // Nothing running: the address is still printed, and the reason goes beside it.
    let (silent, port) = silent_address().await;
    let outcome = open_dashboard(
        OpenRequest {
            print_only: true,
            ..request(&locations, Target::Home, Some(&silent))
        },
        &browser,
    )
    .await;
    assert!(browser.opened().is_empty());
    assert!(!outcome.ok && !outcome.opened);
    assert_eq!(outcome.stdout, [format!("{silent}/")]);
    assert!(outcome.stderr[0].contains("FailureMode is not running"), "{outcome:?}");
    assert_eq!(outcome.stderr[1], format!("To start it: failuremode local --port {port}"));
}

#[tokio::test]
async fn the_port_the_service_was_installed_on_is_used_without_being_given() {
    let home = ScratchHome::new("service-port");
    let locations = home.locations();
    // The companion answers at the service file's port, so the default is never tried.
    let companion = fake_companion().await;
    write_service_file(&locations, &home.path, companion.port);

    let browser = Recorder::default();
    let outcome = open_dashboard(request(&locations, Target::Home, None), &browser).await;
    assert!(outcome.ok && outcome.opened, "{outcome:?}");
    assert_eq!(browser.opened(), [format!("{}/", companion.url)]);
    assert!(!browser.opened()[0].contains(":4318"));
}

#[tokio::test]
async fn where_no_browser_can_open_the_address_is_given_instead() {
    let home = ScratchHome::new("no-browser");
    let locations = home.locations();
    let companion = fake_companion().await;

    let browser = Recorder::default();
    let outcome = open_dashboard(
        OpenRequest {
            no_browser: Some("this is a remote session"),
            ..request(&locations, Target::Home, Some(&companion.url))
        },
        &browser,
    )
    .await;
    assert!(browser.opened().is_empty());
    assert!(outcome.ok && !outcome.opened, "{outcome:?}");
    let url = format!("{}/", companion.url);
    assert_eq!(
        outcome.stdout,
        [
            "No browser was opened, because this is a remote session.".to_string(),
            format!("To see the FailureMode dashboard, open this address in a browser: {url}"),
        ]
    );
}

// ---------------------------------------------------------------------------------------
// The team hub
// ---------------------------------------------------------------------------------------

#[tokio::test]
async fn no_hub_set_up_means_nothing_to_open() {
    let home = ScratchHome::new("no-hub");
    let locations = home.locations();
    let browser = Recorder::default();
    let outcome = open_dashboard(hub_request(&locations, HubSources::default()), &browser).await;
    assert!(browser.opened().is_empty());
    assert!(!outcome.ok && !outcome.opened && outcome.url.is_none());
    assert_eq!(
        outcome.stderr,
        [
            "No team hub is set up on this computer, so there is nothing to open.",
            "To open this computer's own dashboard: failuremode open",
        ]
    );
}

#[tokio::test]
async fn the_hub_in_config_toml_is_opened_at_its_dashboard() {
    let home = ScratchHome::new("hub-config");
    let locations = home.locations();
    let hub = fake_companion().await;
    std::fs::create_dir_all(&locations.config_dir).unwrap();
    std::fs::write(locations.config_file(), format!("hub_url = \"{}/\"\n", hub.url)).unwrap();

    let browser = Recorder::default();
    let outcome = open_dashboard(hub_request(&locations, HubSources::default()), &browser).await;
    let url = format!("{}/", hub.url);
    assert_eq!(browser.opened(), std::slice::from_ref(&url));
    assert!(outcome.ok && outcome.opened, "{outcome:?}");
    assert_eq!(
        outcome.stdout,
        [
            format!("Opened your team hub in your browser: {url}"),
            "To open this computer's own dashboard: failuremode open".to_string(),
        ]
    );
    assert!(outcome.stderr.is_empty());

    // A page on the hub.
    let browser = Recorder::default();
    let outcome = open_dashboard(
        OpenRequest {
            target: Target::Inbox,
            ..hub_request(&locations, HubSources::default())
        },
        &browser,
    )
    .await;
    assert_eq!(browser.opened(), [format!("{}/?view=issues", hub.url)]);
    assert!(outcome.stdout[0].starts_with("Opened the Inbox on your team hub in your browser"));
}

#[tokio::test]
async fn the_hub_named_in_the_environment_is_opened_without_its_secrets() {
    let home = ScratchHome::new("hub-env");
    let locations = home.locations();
    let hub = fake_companion().await;
    let with_secrets = format!(
        "http://someone:hunter2@127.0.0.1:{}/team?token=abc",
        hub.port
    );

    for sources in [
        HubSources {
            sync_to_env: Some(with_secrets.clone()),
            hub_url_env: None,
        },
        HubSources {
            sync_to_env: None,
            hub_url_env: Some(with_secrets.clone()),
        },
    ] {
        let browser = Recorder::default();
        let outcome = open_dashboard(hub_request(&locations, sources), &browser).await;
        assert!(outcome.ok && outcome.opened, "{outcome:?}");
        assert_eq!(browser.opened(), [format!("{}/", hub.url)]);
        let said = format!("{outcome:?}");
        for secret in ["someone", "hunter2", "token=abc", "/team"] {
            assert!(!said.contains(secret), "{secret} in {said}");
        }
    }
}

#[tokio::test]
async fn a_hub_that_does_not_answer_is_not_opened() {
    let home = ScratchHome::new("hub-silent");
    let locations = home.locations();
    let (silent, _) = silent_address().await;

    let browser = Recorder::default();
    let started = std::time::Instant::now();
    let outcome = open_dashboard(
        hub_request(
            &locations,
            HubSources {
                sync_to_env: Some(silent.clone()),
                hub_url_env: None,
            },
        ),
        &browser,
    )
    .await;
    assert!(started.elapsed() < std::time::Duration::from_secs(3), "a refused connection is quick");
    assert!(browser.opened().is_empty());
    assert!(!outcome.ok && !outcome.opened);
    assert!(outcome.stdout.is_empty());
    assert_eq!(
        outcome.stderr,
        [
            format!("The team hub at {silent} does not answer from this computer, so nothing was opened."),
            "Check that you are on your team's network or VPN.".to_string(),
            "To open this computer's own dashboard: failuremode open".to_string(),
        ]
    );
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
        format!("#!/bin/sh\nprintf '%s\\n' \"$1\" >> '{}'\n", record.display()),
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    (script, record)
}

/// The built `failuremode` program with a scratch home, no FailureMode settings from the
/// surrounding environment, no remote session, and the recorder as its browser.
fn program(home: &ScratchHome, script: &Path) -> tokio::process::Command {
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_failuremode"));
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
    command
        .env("HOME", &home.path)
        .env("FAILUREMODE_OPEN_WITH", script)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    command
}

struct Ran {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

async fn run(mut command: tokio::process::Command, args: &[&str]) -> Ran {
    let output = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        command.args(args).output(),
    )
    .await
    .expect("the program finished within 30 seconds")
    .expect("start failuremode");
    Ran {
        code: output.status.code(),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_program_prints_or_opens_the_address() {
    let home = ScratchHome::new("program");
    let (script, record) = recorder_script(&home);
    let companion = fake_companion().await;

    // --print: the address alone on stdout, and no browser.
    let ran = run(program(&home, &script), &["open", "--print", "--server", &companion.url]).await;
    assert_eq!(ran.code, Some(0), "{}{}", ran.stdout, ran.stderr);
    assert_eq!(ran.stdout, format!("{}/\n", companion.url));
    assert!(!record.exists(), "--print opens nothing");

    // A page, opened with the browser opener.
    let ran = run(program(&home, &script), &["open", "--server", &companion.url, "inbox"]).await;
    assert_eq!(ran.code, Some(0), "{}{}", ran.stdout, ran.stderr);
    let url = format!("{}/?view=issues", companion.url);
    assert_eq!(std::fs::read_to_string(&record).unwrap(), format!("{url}\n"));
    assert_eq!(ran.stdout, format!("Opened the Inbox in your browser: {url}\n"));
    std::fs::remove_file(&record).unwrap();

    // FAILUREMODE_URL stands in for --server.
    let mut command = program(&home, &script);
    command.env("FAILUREMODE_URL", &companion.url);
    let ran = run(command, &["open", "--print"]).await;
    assert_eq!(ran.code, Some(0), "{}{}", ran.stdout, ran.stderr);
    assert_eq!(ran.stdout, format!("{}/\n", companion.url));

    // A remote session: no browser, and the address to open by hand.
    let mut command = program(&home, &script);
    command.env("SSH_CONNECTION", "10.0.0.1 50000 10.0.0.2 22");
    let ran = run(command, &["open", "--server", &companion.url]).await;
    assert_eq!(ran.code, Some(0), "{}{}", ran.stdout, ran.stderr);
    assert!(!record.exists(), "no browser in a remote session");
    assert_eq!(
        ran.stdout,
        format!(
            "No browser was opened, because this is a remote session.\n\
             To see the FailureMode dashboard, open this address in a browser: {}/\n",
            companion.url
        )
    );

    // Nothing running there: exit 1, and the reason.
    let (silent, port) = silent_address().await;
    let ran = run(program(&home, &script), &["open", "--server", &silent]).await;
    assert_eq!(ran.code, Some(1), "{}{}", ran.stdout, ran.stderr);
    assert!(ran.stdout.is_empty(), "{}", ran.stdout);
    assert!(ran.stderr.contains("FailureMode is not running"), "{}", ran.stderr);
    assert!(ran.stderr.contains(&format!("failuremode local --port {port}")), "{}", ran.stderr);
    assert!(!record.exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn the_program_refuses_what_it_cannot_open() {
    let home = ScratchHome::new("program-refuses");
    let (script, record) = recorder_script(&home);
    let companion = fake_companion().await;

    let ran = run(program(&home, &script), &["open", "nonsense", "--server", &companion.url]).await;
    assert_eq!(ran.code, Some(2), "{}{}", ran.stdout, ran.stderr);
    assert!(
        ran.stderr.contains("`nonsense` is not something FailureMode can open."),
        "{}",
        ran.stderr
    );

    // --hub and --server name two different places: the argument parser refuses.
    let ran = run(program(&home, &script), &["open", "--hub", "--server", "x"]).await;
    assert_eq!(ran.code, Some(2), "{}{}", ran.stdout, ran.stderr);
    assert!(ran.stderr.contains("--server"), "{}", ran.stderr);
    assert!(!record.exists());

    // FAILUREMODE_URL, set for the hooks, does not count as --server: --hub still runs.
    let mut command = program(&home, &script);
    command.env("FAILUREMODE_URL", &companion.url);
    let ran = run(command, &["open", "--hub"]).await;
    assert_eq!(ran.code, Some(1), "{}{}", ran.stdout, ran.stderr);
    assert_eq!(
        ran.stderr,
        "No team hub is set up on this computer, so there is nothing to open.\n\
         To open this computer's own dashboard: failuremode open\n"
    );
    assert!(!record.exists());

    let ran = run(program(&home, &script), &["--help"]).await;
    assert_eq!(ran.code, Some(0));
    assert!(
        ran.stdout.lines().any(|line| line.trim_start().starts_with("open ")),
        "{}",
        ran.stdout
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn local_open_opens_the_dashboard_once_it_is_running() {
    use tokio::io::{AsyncBufReadExt, BufReader};

    let home = ScratchHome::new("local-open");
    let (script, record) = recorder_script(&home);
    let db = home.path.join("x.db").display().to_string();

    // Port 0 asks for any free port, so this never meets a server that is already running.
    let mut command = program(&home, &script);
    let mut child = command
        .args(["local", "--open", "--host", "127.0.0.1", "--port", "0", "--db", &db])
        .spawn()
        .expect("start failuremode local");

    let (lines_in, mut lines_out) = tokio::sync::mpsc::unbounded_channel::<String>();
    let printed = BufReader::new(child.stdout.take().unwrap());
    let logged = BufReader::new(child.stderr.take().unwrap());
    let forward = lines_in.clone();
    tokio::spawn(async move {
        let mut lines = printed.lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let _ = forward.send(line);
        }
    });
    tokio::spawn(async move {
        let mut lines = logged.lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let _ = lines_in.send(line);
        }
    });

    let prefix = "FailureMode is running. Open http://127.0.0.1:";
    let mut seen = String::new();
    let mut port = None;
    let mut opened = String::new();
    let waited = tokio::time::timeout(std::time::Duration::from_secs(30), async {
        loop {
            while let Ok(line) = lines_out.try_recv() {
                if port.is_none() {
                    if let Some(at) = line.find(prefix) {
                        let digits: String = line[at + prefix.len()..]
                            .chars()
                            .take_while(char::is_ascii_digit)
                            .collect();
                        port = digits.parse::<u16>().ok();
                    }
                }
                seen.push_str(&line);
                seen.push('\n');
            }
            opened = std::fs::read_to_string(&record).unwrap_or_default();
            if port.is_some() && !opened.is_empty() && seen.contains("Opened the FailureMode dashboard") {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    })
    .await;
    let _ = child.kill().await;
    assert!(waited.is_ok(), "in 30 seconds it said only this:\n{seen}\nand opened: {opened:?}");
    let port = port.unwrap();
    assert_ne!(port, 0);
    assert_eq!(opened, format!("http://127.0.0.1:{port}/\n"));
    assert!(
        seen.contains(&format!("Opened the FailureMode dashboard in your browser: http://127.0.0.1:{port}/")),
        "{seen}"
    );
}
