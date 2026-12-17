//! Tests for `status`, `pause`, `resume`, `stop`, `start`, `disconnect`, `remove` and for
//! hook runs the server could not take.
//!
//! Nothing here touches the real machine. Every test works in its own scratch home folder,
//! talks only to servers it starts itself on a free port, and hands in `FakeController`
//! wherever the service manager would be called.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::{Duration, Utc};
use fm_capture::claude_hook::{
    connect_claude_settings, connect_mcp_config, count_failuremode_claude_hooks,
    disconnect_claude_settings, disconnect_mcp_config, process_claude_hook_event_at,
    read_hook_status, HookPaths,
};
use fm_capture::CaptureConfig;
use fm_server::daemon::{
    install_daemon_with, uninstall_daemon_with, DaemonInstallSpec, ServiceController,
};
use fm_server::lifecycle::pause::{self, PauseReading, PauseState};
use fm_server::lifecycle::{
    check_install_address, companion_url, confirm_removal, gather_status, install_service,
    InstallAddress, InstallShown, parse_pause_length, pause_capture, remove_everything,
    render_remove, render_status, resume_capture, start_service, stop_service, ItemStatus,
    Locations, RemoveOptions, StatusInputs, WaitPolicy,
};
use serde_json::{json, Value};
use tokio::io::AsyncWriteExt;
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use uuid::Uuid;

const BINARY: &str = "/usr/local/bin/failuremode";
const SYNTHETIC_PRIVKEY: &str =
    "0x4c0883a69102937d6231471b5dbb6204fe5129617082792ae468d01a3f362318";

// ---------------------------------------------------------------------------------------
// Scaffolding
// ---------------------------------------------------------------------------------------

/// A scratch home folder that is deleted when the test ends.
struct ScratchHome {
    path: PathBuf,
}

impl ScratchHome {
    fn new(label: &str) -> Self {
        let path = std::env::temp_dir().join(format!("fm-lifecycle-{label}-{}", Uuid::new_v4()));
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

/// Stands in for `launchctl` / `systemctl`. Records every call it receives.
#[derive(Default)]
struct FakeController {
    loaded: Mutex<bool>,
    load_fails_with: Option<String>,
    unload_fails_with: Option<String>,
    calls: Mutex<Vec<String>>,
    /// The process id of the service it starts: a new one on every load, as a real
    /// service manager gives. `None` when the test has no service process.
    service_pid: Option<Arc<AtomicU32>>,
}

impl FakeController {
    fn running() -> Self {
        Self {
            loaded: Mutex::new(true),
            ..Self::default()
        }
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }

    fn changes(&self) -> Vec<String> {
        self.calls()
            .into_iter()
            .filter(|call| call != "is_loaded")
            .collect()
    }
}

impl ServiceController for FakeController {
    fn load(&self, _service_path: &Path) -> Result<(), String> {
        self.calls.lock().unwrap().push("load".to_string());
        if let Some(err) = &self.load_fails_with {
            return Err(err.clone());
        }
        if let Some(pid) = &self.service_pid {
            pid.fetch_add(1, Ordering::SeqCst);
        }
        *self.loaded.lock().unwrap() = true;
        Ok(())
    }

    fn unload(&self, _service_path: &Path) -> Result<(), String> {
        self.calls.lock().unwrap().push("unload".to_string());
        if let Some(err) = &self.unload_fails_with {
            return Err(err.clone());
        }
        *self.loaded.lock().unwrap() = false;
        Ok(())
    }

    fn is_loaded(&self) -> Result<bool, String> {
        self.calls.lock().unwrap().push("is_loaded".to_string());
        Ok(*self.loaded.lock().unwrap())
    }
}

/// A stand-in companion: answers `/healthz` and collects whatever is posted to `/v1/runs`.
struct FakeCompanion {
    url: String,
    runs: Arc<Mutex<Vec<Value>>>,
    handle: JoinHandle<()>,
}

impl FakeCompanion {
    async fn start() -> Self {
        Self::start_on(TcpListener::bind("127.0.0.1:0").await.unwrap(), StatusCode::CREATED).await
    }

    async fn start_on(listener: TcpListener, answer: StatusCode) -> Self {
        let runs: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
        let app = Router::new()
            .route(
                "/healthz",
                get(|| async { Json(json!({"status": "ok", "version": "9.9.9", "mode": "local"})) }),
            )
            .route(
                "/v1/runs",
                post(
                    move |State(runs): State<Arc<Mutex<Vec<Value>>>>, Json(body): Json<Value>| async move {
                        if answer.is_success() {
                            runs.lock().unwrap().push(body);
                        }
                        answer
                    },
                ),
            )
            .with_state(Arc::clone(&runs));
        let url = format!("http://{}", listener.local_addr().unwrap());
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Self { url, runs, handle }
    }

    fn received(&self) -> Vec<Value> {
        self.runs.lock().unwrap().clone()
    }
}

/// A stand-in companion that also reports a process id in `/healthz`, read from `pid`.
async fn companion_with_pid(pid: Arc<AtomicU32>) -> (String, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new().route(
        "/healthz",
        get(move || {
            let pid = pid.load(Ordering::SeqCst);
            async move { Json(json!({"status": "ok", "version": "9.9.9", "mode": "local", "pid": pid})) }
        }),
    );
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (url, handle)
}

impl Drop for FakeCompanion {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

/// An address on this machine where nothing is listening.
async fn silent_address() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener);
    format!("http://{addr}")
}

fn quick() -> WaitPolicy {
    WaitPolicy {
        attempts: 3,
        delay: std::time::Duration::from_millis(10),
    }
}

/// Every file under a folder with its contents, to prove that nothing changed.
fn snapshot(root: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut files = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in std::fs::read_dir(&dir).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                pending.push(path);
            } else {
                files.push((path.clone(), std::fs::read(&path).unwrap()));
            }
        }
    }
    files.sort();
    files
}

fn capture_config(server_url: &str) -> CaptureConfig {
    let mut cfg = CaptureConfig::local_default("claude-code");
    cfg.server_url = server_url.to_string();
    cfg.api_key = None;
    cfg.timeout_ms = 500;
    cfg
}

fn tool_event(session: &str) -> String {
    json!({
        "session_id": session,
        "hook_event_name": "PostToolUse",
        "tool_name": "crm_search",
        "tool_input": { "signer_key": SYNTHETIC_PRIVKEY },
        "tool_response": { "items": [1, 2, 3] }
    })
    .to_string()
}

fn stop_event(session: &str) -> String {
    json!({
        "session_id": session,
        "hook_event_name": "Stop",
        "last_assistant_message": "Done."
    })
    .to_string()
}

/// Plays one whole agent session through the hook: one tool call, then `Stop`.
async fn play_session(session: &str, server_url: &str, paths: &HookPaths) -> bool {
    let cfg = capture_config(server_url);
    process_claude_hook_event_at(&tool_event(session), None, cfg.clone(), paths)
        .await
        .unwrap();
    process_claude_hook_event_at(&stop_event(session), None, cfg, paths)
        .await
        .unwrap()
}

/// Fills a scratch home with everything `failuremode remove` looks after.
fn fill_home(home: &ScratchHome) -> Locations {
    let locations = home.locations();
    std::fs::create_dir_all(locations.service_file.parent().unwrap()).unwrap();
    std::fs::write(&locations.service_file, "service file").unwrap();

    std::fs::create_dir_all(locations.claude_settings.parent().unwrap()).unwrap();
    std::fs::write(&locations.claude_settings, "{\"theme\": \"dark\"}\n").unwrap();
    connect_claude_settings(&locations.claude_settings, BINARY, "http://127.0.0.1:1").unwrap();

    std::fs::create_dir_all(&locations.config_dir).unwrap();
    std::fs::write(locations.config_file(), "department_id = \"ops\"\n").unwrap();

    std::fs::create_dir_all(locations.data_dir.join("sessions")).unwrap();
    std::fs::write(locations.data_dir.join("state.db"), vec![0u8; 4096]).unwrap();
    std::fs::write(locations.data_dir.join("sessions/s1.jsonl"), "{}\n").unwrap();
    locations
}

/// A program named `failuremode` that is there and can be run, and hooks in the settings
/// file that run it. Returns the program's path.
fn connect_with_a_program_that_exists(home: &ScratchHome, locations: &Locations) -> String {
    use std::os::unix::fs::PermissionsExt;
    let program = home.path.join("bin/failuremode");
    std::fs::create_dir_all(program.parent().unwrap()).unwrap();
    std::fs::write(&program, "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    let program = program.display().to_string();
    connect_claude_settings(&locations.claude_settings, &program, "http://127.0.0.1:1").unwrap();
    program
}

fn remove_options(server_url: &str, dry_run: bool, delete_data: bool) -> RemoveOptions {
    RemoveOptions {
        dry_run,
        delete_data,
        binary_path: BINARY.to_string(),
        server_url: server_url.to_string(),
    }
}

fn status_of(report: &fm_server::lifecycle::RemoveReport, name: &str) -> ItemStatus {
    report
        .items
        .iter()
        .find(|item| item.name == name)
        .unwrap_or_else(|| panic!("no item named {name}"))
        .status
}

// ---------------------------------------------------------------------------------------
// Pause
// ---------------------------------------------------------------------------------------

#[test]
fn pause_file_has_exactly_the_agreed_shape() {
    let home = ScratchHome::new("pause-shape");
    let file = home.locations().pause_file();
    assert_eq!(file, home.path.join(".failuremode/paused.json"));

    pause_capture(&file, None, None, Utc::now()).unwrap();
    let written: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    let keys: Vec<&String> = written.as_object().unwrap().keys().collect();
    assert_eq!(keys, ["paused_at", "reason", "until"]);
    assert!(written["until"].is_null());
    assert!(written["reason"].is_null());
    assert!(chrono::DateTime::parse_from_rfc3339(written["paused_at"].as_str().unwrap()).is_ok());

    pause_capture(
        &file,
        Some(Duration::minutes(30)),
        Some("client call".to_string()),
        Utc::now(),
    )
    .unwrap();
    let written: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert!(chrono::DateTime::parse_from_rfc3339(written["until"].as_str().unwrap()).is_ok());
    assert_eq!(written["reason"], "client call");
}

#[test]
fn pause_is_in_force_until_its_time_passes() {
    let home = ScratchHome::new("pause-expiry");
    let file = home.locations().pause_file();
    let now = Utc::now();

    assert_eq!(pause::read_pause(&file, now), PauseReading::NotPaused);
    assert!(!pause::is_paused(&file));

    let forever = PauseState {
        paused_at: now,
        until: None,
        reason: None,
    };
    pause::write_pause(&file, &forever).unwrap();
    assert!(pause::is_paused(&file));
    assert!(pause::read_pause(&file, now + Duration::days(400)).is_paused());

    let timed = PauseState {
        paused_at: now,
        until: Some(now + Duration::minutes(30)),
        reason: None,
    };
    pause::write_pause(&file, &timed).unwrap();
    assert!(pause::read_pause(&file, now + Duration::minutes(29)).is_paused());
    assert_eq!(
        pause::read_pause(&file, now + Duration::minutes(31)),
        PauseReading::NotPaused,
        "an expired pause file means capture is on"
    );
    assert!(file.exists(), "reading never deletes the file");

    // A file written by hand, in the agreed shape, is honoured.
    std::fs::write(
        &file,
        r#"{"paused_at": "2020-01-01T00:00:00Z", "until": "2020-01-01T01:00:00Z", "reason": null}"#,
    )
    .unwrap();
    assert!(!pause::is_paused(&file));
    std::fs::write(
        &file,
        r#"{"paused_at": "2020-01-01T00:00:00Z", "until": null, "reason": "holiday"}"#,
    )
    .unwrap();
    assert!(pause::is_paused(&file));

    // A file nobody can read still means "do not record".
    std::fs::write(&file, "not json").unwrap();
    assert!(matches!(
        pause::read_pause(&file, now),
        PauseReading::Unreadable(_)
    ));
    assert!(pause::is_paused(&file));

    assert!(pause::clear_pause(&file).unwrap());
    assert!(!pause::clear_pause(&file).unwrap());
    assert!(!pause::is_paused(&file));
}

#[test]
fn pause_and_resume_say_so_when_there_is_nothing_to_change() {
    let home = ScratchHome::new("pause-twice");
    let file = home.locations().pause_file();
    let now = Utc::now();

    let first = pause_capture(&file, None, None, now).unwrap();
    assert!(first.changed && !first.was_already_paused);
    assert!(first.message.contains("Capture is paused until you turn it back on."));
    assert!(first.message.contains("Nothing was deleted"));
    assert!(first.message.contains("failuremode resume"));

    let again = pause_capture(&file, None, None, now + Duration::minutes(5)).unwrap();
    assert!(!again.changed && again.was_already_paused);
    assert!(again.message.contains("already paused"));
    assert!(again.message.contains("Nothing changed"));
    assert_eq!(again.paused_at, first.paused_at);

    // A new end time replaces the old one and keeps the original start.
    let timed = pause_capture(&file, Some(Duration::hours(2)), None, now + Duration::minutes(5)).unwrap();
    assert!(timed.changed && timed.was_already_paused);
    assert!(timed.message.contains("was already paused"));
    assert!(timed.message.contains("2 hours"));
    assert_eq!(timed.paused_at, first.paused_at);
    assert!(timed.until.is_some());

    let resumed = resume_capture(&file, now + Duration::minutes(6)).unwrap();
    assert!(resumed.was_paused && !resumed.paused);
    assert!(resumed.message.contains("Capture is on again"));
    assert!(!file.exists());

    let resumed_again = resume_capture(&file, now + Duration::minutes(7)).unwrap();
    assert!(!resumed_again.was_paused);
    assert!(resumed_again.message.contains("already on"));

    // An expired pause counts as "already on", and its file is tidied away.
    pause_capture(&file, Some(Duration::minutes(1)), None, now).unwrap();
    let late = resume_capture(&file, now + Duration::minutes(10)).unwrap();
    assert!(!late.was_paused);
    assert!(!file.exists());
}

#[test]
fn pause_length_accepts_plain_units_and_explains_mistakes() {
    assert_eq!(parse_pause_length("30m").unwrap(), Duration::minutes(30));
    assert_eq!(parse_pause_length("2h").unwrap(), Duration::hours(2));
    assert_eq!(parse_pause_length("1d").unwrap(), Duration::days(1));
    assert_eq!(parse_pause_length(" 45 min ").unwrap(), Duration::minutes(45));
    for bad in ["", "30", "m", "0m", "-5m", "2 fortnights", "9999d"] {
        let err = parse_pause_length(bad).unwrap_err();
        assert!(err.contains("30m, 2h or 1d"), "{bad:?} gave: {err}");
    }
}

// ---------------------------------------------------------------------------------------
// The real program: hook, pause, status and resume in a scratch home
// ---------------------------------------------------------------------------------------

/// Runs the built `failuremode` program with a scratch home and no FailureMode settings
/// from the surrounding environment.
async fn run_program(home: &Path, args: &[&str], stdin: Option<&str>) -> (bool, String) {
    run_program_with(home, &[], args, stdin).await
}

/// [`run_program`] with these environment variables set as well.
async fn run_program_with(
    home: &Path,
    vars: &[(&str, &str)],
    args: &[&str],
    stdin: Option<&str>,
) -> (bool, String) {
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_failuremode"));
    for (key, _) in std::env::vars() {
        if key.starts_with("FAILUREMODE_")
            || key.starts_with("FM_")
            || key == "CLAUDE_CONFIG_DIR"
        {
            command.env_remove(key);
        }
    }
    command.envs(vars.iter().copied());
    command
        .args(args)
        .env("HOME", home)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().expect("start failuremode");
    let mut pipe = child.stdin.take().unwrap();
    if let Some(text) = stdin {
        pipe.write_all(text.as_bytes()).await.unwrap();
    }
    drop(pipe);
    let output = child.wait_with_output().await.unwrap();
    (
        output.status.success(),
        format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ),
    )
}

#[test]
fn claude_settings_follow_claude_config_dir() {
    let home = "/Users/you";
    let settings = |dir: Option<&str>, start: Option<&Path>| {
        Locations::from_vars(home, dir, start).unwrap().claude_settings
    };
    assert_eq!(settings(None, None), Path::new("/Users/you/.claude/settings.json"));
    assert_eq!(settings(Some("  "), None), Path::new("/Users/you/.claude/settings.json"));
    assert_eq!(
        settings(Some("/Volumes/work/claude"), None),
        Path::new("/Volumes/work/claude/settings.json")
    );
    assert_eq!(
        settings(Some("~/.config/claude"), None),
        Path::new("/Users/you/.config/claude/settings.json")
    );
    assert_eq!(
        settings(Some("claude-config"), Some(Path::new("/Users/you/project"))),
        Path::new("/Users/you/project/claude-config/settings.json")
    );
    // Only Claude Code's file moves: FailureMode's own folders stay in the home folder.
    let moved = Locations::from_vars(home, Some("/Volumes/work/claude"), None).unwrap();
    assert_eq!(moved.data_dir, Path::new("/Users/you/.failuremode"));
    assert!(Locations::from_vars("", Some("/Volumes/work/claude"), None).is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn connect_status_and_disconnect_use_the_settings_in_claude_config_dir() {
    let home = ScratchHome::new("claude-config-dir");
    let config = home.path.join("claude-elsewhere");
    let config_dir = config.to_str().unwrap();
    let moved = config.join("settings.json");
    let usual = home.path.join(".claude/settings.json");
    let vars = [("CLAUDE_CONFIG_DIR", config_dir)];
    let silent = silent_address().await;

    let (ok, said) = run_program_with(
        &home.path,
        &vars,
        &["connect", "claude", "--server", &silent],
        None,
    )
    .await;
    assert!(ok, "{said}");
    assert!(moved.exists(), "{said}");
    assert!(!usual.exists(), "the usual file is left alone: {said}");
    assert!(said.contains(&moved.display().to_string()), "{said}");

    let (_, said) = run_program_with(
        &home.path,
        &vars,
        &["status", "--json", "--server", &silent],
        None,
    )
    .await;
    let status: Value = serde_json::from_str(&said).expect(&said);
    assert_eq!(status["claude_code"]["connected"], json!(true), "{said}");
    assert_eq!(status["claude_code"]["hooks"], json!(3), "{said}");

    let (ok, said) =
        run_program_with(&home.path, &vars, &["disconnect", "claude"], None).await;
    assert!(ok, "{said}");
    let left = std::fs::read_to_string(&moved).unwrap();
    assert!(!left.contains("failuremode"), "{left}");
    assert!(!usual.exists());
}

/// A stand-in hub: answers `/healthz`, and `/v1/session` takes only `good_key`.
async fn fake_hub(good_key: &'static str) -> (String, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new()
        .route(
            "/healthz",
            get(|| async { Json(json!({"status": "ok", "mode": "server", "auth_required": true})) }),
        )
        .route(
            "/v1/session",
            get(move |headers: axum::http::HeaderMap| async move {
                let given = headers
                    .get("authorization")
                    .and_then(|value| value.to_str().ok())
                    .unwrap_or_default()
                    .to_string();
                if given == format!("Bearer {good_key}") {
                    (
                        StatusCode::OK,
                        Json(json!({"auth_required": true, "authenticated": true, "access": {"sync": true}})),
                    )
                } else {
                    (StatusCode::UNAUTHORIZED, Json(json!({"error": "unauthorized"})))
                }
            }),
        );
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (url, handle)
}

/// The `config_and_hub_sync` check from `failuremode doctor --json`, and everything it printed.
async fn doctor_hub_check(home: &Path, vars: &[(&str, &str)], args: &[&str]) -> (Value, String) {
    let silent = silent_address().await;
    let db = home.join("doctor.db");
    let mut all = vec!["doctor", "--json", "--server", &silent, "--db", db.to_str().unwrap()];
    all.extend_from_slice(args);
    let (_, said) = run_program_with(home, vars, &all, None).await;
    let report: Value = serde_json::from_str(&said).expect(&said);
    let check = report["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|check| check["name"] == "config_and_hub_sync")
        .cloned()
        .expect(&said);
    (check, said)
}

#[tokio::test(flavor = "multi_thread")]
async fn doctor_checks_the_hub_and_the_sync_key_given_with_sync_to() {
    const GOOD: &str = "fm-test-good-sync-key-0001";
    const WRONG: &str = "fm-test-wrong-sync-key-0002";
    let home = ScratchHome::new("doctor-sync-to");
    let (hub, hub_task) = fake_hub(GOOD).await;

    // The key the hub takes, given the way `failuremode local --sync-to` takes it.
    let (check, said) = doctor_hub_check(
        &home.path,
        &[("FAILUREMODE_SYNC_TO", &hub), ("FAILUREMODE_SYNC_API_KEY", GOOD)],
        &[],
    )
    .await;
    assert_eq!(check["status"], "pass", "{said}");
    assert_eq!(
        check["detail"],
        format!("Hub configured and reachable at {hub}, and it takes this computer's sync key.")
    );
    assert!(!said.contains(GOOD), "the key is never printed");

    // A key the hub turns down: the hub was reached, the key is what failed.
    let (check, said) =
        doctor_hub_check(&home.path, &[], &["--sync-to", &hub, "--sync-api-key", WRONG]).await;
    assert_eq!(check["status"], "warn", "{said}");
    assert_eq!(
        check["detail"],
        format!(
            "The hub at {hub} answers, but it turned down this computer's sync key (HTTP 401), so its runs will not reach the hub. The key is wrong, revoked or for another hub. \
             Next: ask the hub's admin for a new sync key and give it with --sync-api-key (or FAILUREMODE_SYNC_API_KEY) where the companion is started."
        )
    );
    assert!(!said.contains(WRONG), "the key is never printed");

    // No key at all.
    let (check, said) = doctor_hub_check(&home.path, &[], &["--sync-to", &hub]).await;
    assert_eq!(check["status"], "warn", "{said}");
    assert!(
        check["detail"]
            .as_str()
            .unwrap()
            .starts_with(&format!("The hub at {hub} answers, but it asks for a sync key and this computer has none")),
        "{said}"
    );

    // The hub cannot be reached: that is what failed, and the key was not tried.
    hub_task.abort();
    let gone = silent_address().await;
    let (check, said) =
        doctor_hub_check(&home.path, &[], &["--sync-to", &gone, "--sync-api-key", WRONG]).await;
    assert_eq!(check["status"], "warn", "{said}");
    assert_eq!(
        check["detail"],
        format!(
            "The hub at {gone} could not be reached (could not connect to the hub), so the sync key was not checked. Runs wait on this computer and are sent when the hub answers. \
             Next: check that the hub is running, that the address is right, and that this computer can reach it (for example on the company network or VPN)."
        )
    );
    assert!(!said.contains(WRONG), "the key is never printed");
}

#[tokio::test(flavor = "multi_thread")]
async fn hook_records_nothing_while_paused_and_resumes_cleanly() {
    let home = ScratchHome::new("hook-paused");
    let companion = FakeCompanion::start().await;
    let sessions = home.path.join(".failuremode/sessions");
    let hook = ["hook", "--server", companion.url.as_str()];

    let (ok, out) = run_program(&home.path, &["pause", "--for", "30m"], None).await;
    assert!(ok, "{out}");
    assert!(out.contains("Capture is paused until"), "{out}");
    assert!(out.contains("30 minutes"), "{out}");

    // Paused: the hook exits cleanly, buffers nothing and sends nothing.
    let (ok, out) = run_program(&home.path, &hook, Some(&tool_event("s1"))).await;
    assert!(ok, "the hook must exit 0 while paused: {out}");
    let (ok, _) = run_program(&home.path, &hook, Some(&stop_event("s1"))).await;
    assert!(ok);
    assert!(!sessions.exists(), "nothing may be buffered while paused");
    assert!(companion.received().is_empty(), "nothing may be sent while paused");
    assert!(!home.path.join(".failuremode/hook-status.json").exists());
    // The run is counted, so the pause is not silent.
    assert_eq!(pause::not_recorded_count(&home.locations().pause_file()), 1);

    let (ok, out) = run_program(
        &home.path,
        &["status", "--server", companion.url.as_str()],
        None,
    )
    .await;
    assert!(ok, "{out}");
    assert!(out.contains("running at"), "{out}");
    assert!(out.contains("version 9.9.9"), "{out}");
    assert!(out.contains("paused until"), "{out}");
    assert!(out.contains("1 run arrived and was not recorded"), "{out}");
    assert!(out.contains("failuremode resume"), "{out}");

    let (ok, out) = run_program(&home.path, &["pause", "--for", "soon"], None).await;
    assert!(!ok, "a pause length nobody can read must be refused");
    assert!(out.contains("30m, 2h or 1d"), "{out}");

    let (ok, out) = run_program(&home.path, &["resume"], None).await;
    assert!(ok, "{out}");
    assert!(out.contains("Capture is on again"), "{out}");
    assert!(
        out.contains("1 run arrived while it was paused and was not recorded."),
        "{out}"
    );

    // Resumed: the same two events are buffered, sent, and scrubbed on the way.
    let (ok, _) = run_program(&home.path, &hook, Some(&tool_event("s2"))).await;
    assert!(ok);
    assert!(sessions.join("s2.jsonl").exists());
    let (ok, _) = run_program(&home.path, &hook, Some(&stop_event("s2"))).await;
    assert!(ok);
    let received = companion.received();
    assert_eq!(received.len(), 1, "one run after resume");
    assert!(!received[0].to_string().contains(SYNTHETIC_PRIVKEY));

    let (ok, out) = run_program(
        &home.path,
        &["status", "--json", "--server", companion.url.as_str()],
        None,
    )
    .await;
    assert!(ok, "{out}");
    let status: Value = serde_json::from_str(&out).expect("status --json prints JSON");
    assert_eq!(status["capture"]["paused"], false);
    assert_eq!(status["companion"]["running"], true);
    assert_eq!(status["service"]["installed"], false);
    assert_eq!(status["hook_delivery"]["undelivered_count"], 0);
    assert!(status["hook_delivery"]["last_delivered_at"].is_string());
}

// ---------------------------------------------------------------------------------------
// Undelivered runs
// ---------------------------------------------------------------------------------------

#[tokio::test]
async fn runs_the_server_cannot_take_are_kept_counted_and_sent_later() {
    let home = ScratchHome::new("undelivered");
    let paths = home.locations().hook_paths();
    assert_eq!(paths.status_file, home.path.join(".failuremode/hook-status.json"));

    // Hold a port, so the companion can come back on the address the hook already knows.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let url = format!("http://{addr}");
    drop(listener);

    // The companion is down for two whole sessions.
    assert!(!play_session("down-1", &url, &paths).await);
    let after_first = read_hook_status(&paths.status_file).unwrap().unwrap();
    assert_eq!(after_first.undelivered_count, 1);
    assert_eq!(after_first.last_error.as_deref(), Some("connection refused"));
    assert!(after_first.first_undelivered_at.is_some());
    assert!(after_first.last_delivered_at.is_none());

    assert!(!play_session("down-2", &url, &paths).await);
    let after_second = read_hook_status(&paths.status_file).unwrap().unwrap();
    assert_eq!(after_second.undelivered_count, 2);
    assert_eq!(
        after_second.first_undelivered_at, after_first.first_undelivered_at,
        "the outage started with the first run"
    );

    // The file has exactly the agreed keys, and the kept runs are already scrubbed.
    let raw: Value =
        serde_json::from_str(&std::fs::read_to_string(&paths.status_file).unwrap()).unwrap();
    let keys: Vec<&String> = raw.as_object().unwrap().keys().collect();
    assert_eq!(
        keys,
        [
            "first_undelivered_at",
            "last_delivered_at",
            "last_error",
            "last_undelivered_at",
            "undelivered_count"
        ]
    );
    assert!(raw["last_delivered_at"].is_null());
    let kept = snapshot(&paths.undelivered_dir);
    assert_eq!(kept.len(), 2);
    for (path, bytes) in &kept {
        let text = String::from_utf8_lossy(bytes);
        assert!(!text.contains(SYNTHETIC_PRIVKEY), "{} holds a raw secret", path.display());
        assert!(text.contains("crm_search"));
    }
    assert!(
        !paths.sessions_dir.join("down-1.jsonl").exists(),
        "the session buffer moved into the kept run"
    );

    // The companion comes back. The next finished session delivers itself and the backlog.
    let companion = FakeCompanion::start_on(TcpListener::bind(addr).await.unwrap(), StatusCode::CREATED).await;
    assert!(play_session("up-1", &url, &paths).await);

    let received = companion.received();
    assert_eq!(received.len(), 3, "the new run and both kept runs arrive");
    let sessions: Vec<&str> = received
        .iter()
        .filter_map(|run| run["attributes"]["claude.session_id"].as_str())
        .collect();
    for expected in ["up-1", "down-1", "down-2"] {
        assert!(sessions.contains(&expected), "{expected} missing from {sessions:?}");
    }

    let recovered = read_hook_status(&paths.status_file).unwrap().unwrap();
    assert_eq!(recovered.undelivered_count, 0);
    assert!(recovered.first_undelivered_at.is_none());
    assert!(recovered.last_undelivered_at.is_none());
    assert!(recovered.last_error.is_none());
    assert!(recovered.last_delivered_at.is_some());
    assert!(snapshot(&paths.undelivered_dir).is_empty());
}

#[tokio::test]
async fn a_run_the_server_refuses_for_good_is_counted_as_given_up_on() {
    let home = ScratchHome::new("refused");
    let paths = home.locations().hook_paths();
    let refusing = FakeCompanion::start_on(
        TcpListener::bind("127.0.0.1:0").await.unwrap(),
        StatusCode::UNPROCESSABLE_ENTITY,
    )
    .await;

    assert!(!play_session("bad-1", &refusing.url, &paths).await);
    let status = read_hook_status(&paths.status_file).unwrap().unwrap();
    assert_eq!(status.undelivered_count, 0, "sending it again cannot work");
    assert_eq!(status.dropped_count, 1);
    assert!(status.last_dropped_at.is_some());
    assert!(status
        .last_dropped_reason
        .as_deref()
        .unwrap()
        .contains("HTTP 422"));

    // A server that is only having a bad moment keeps the run waiting instead.
    let struggling = FakeCompanion::start_on(
        TcpListener::bind("127.0.0.1:0").await.unwrap(),
        StatusCode::SERVICE_UNAVAILABLE,
    )
    .await;
    assert!(!play_session("later-1", &struggling.url, &paths).await);
    let status = read_hook_status(&paths.status_file).unwrap().unwrap();
    assert_eq!(status.undelivered_count, 1);
    assert_eq!(status.last_error.as_deref(), Some("the server answered HTTP 503"));
    assert_eq!(status.dropped_count, 1);
}

// ---------------------------------------------------------------------------------------
// Disconnect
// ---------------------------------------------------------------------------------------

/// A settings file with its own hooks, other keys, and formatting no tool would produce.
const HAND_WRITTEN_SETTINGS: &str = r#"{
    "theme": "dark",
  "permissions": {"allow": ["Bash(ls:*)"], "deny": []},
    "hooks": {
        "Stop": [
            {"matcher": "*", "hooks": [{"type": "command", "command": "say done"}]}
        ],
        "PreToolUse": [{"matcher": "Bash", "hooks": [{"type": "command", "command": "/usr/local/bin/audit --event pre"}]}]
    },
    "model": "opus"
}
"#;

#[test]
fn disconnect_claude_puts_a_settings_file_back_exactly_as_it_was() {
    let home = ScratchHome::new("disconnect-exact");
    let settings = home.path.join("settings.json");
    std::fs::write(&settings, HAND_WRITTEN_SETTINGS).unwrap();

    let connected = connect_claude_settings(&settings, BINARY, "http://127.0.0.1:1").unwrap();
    assert!(connected.changed);
    assert_eq!(count_failuremode_claude_hooks(&settings, BINARY).unwrap(), 3);
    assert_ne!(std::fs::read_to_string(&settings).unwrap(), HAND_WRITTEN_SETTINGS);

    let result = disconnect_claude_settings(&settings, BINARY).unwrap();
    assert!(result.changed);
    assert_eq!(result.removed, 3);
    assert!(result.restored_from.is_some());
    assert!(result.summary.contains("exactly what it was"));
    assert_eq!(
        std::fs::read_to_string(&settings).unwrap(),
        HAND_WRITTEN_SETTINGS,
        "byte for byte"
    );

    // The backup written first holds the connected file, and is a file of its own.
    let backup = result.backup_path.unwrap();
    assert_ne!(Some(&backup), connected.backup_path.as_ref());
    assert!(backup.to_string_lossy().contains("failuremode-disconnect"));
    assert_eq!(count_failuremode_claude_hooks(&backup, BINARY).unwrap(), 3);
}

#[test]
fn disconnect_claude_keeps_everything_else_when_the_file_changed_since_connect() {
    let home = ScratchHome::new("disconnect-edited");
    let settings = home.path.join("settings.json");
    std::fs::write(&settings, HAND_WRITTEN_SETTINGS).unwrap();
    connect_claude_settings(&settings, BINARY, "http://127.0.0.1:1").unwrap();

    // The person adds a hook of their own beside ours, and a new setting, after connecting.
    let mut edited: Value =
        serde_json::from_str(&std::fs::read_to_string(&settings).unwrap()).unwrap();
    edited["statusLine"] = json!({"type": "command", "command": "date"});
    let fm_entry = edited["hooks"]["PostToolUse"][0]["hooks"].as_array_mut().unwrap();
    fm_entry.push(json!({"type": "command", "command": "echo mine"}));
    std::fs::write(&settings, serde_json::to_string_pretty(&edited).unwrap()).unwrap();

    let result = disconnect_claude_settings(&settings, BINARY).unwrap();
    assert_eq!(result.removed, 3);
    assert!(result.restored_from.is_none());
    assert!(result.summary.contains("other hooks and settings were kept"));

    let after: Value = serde_json::from_str(&std::fs::read_to_string(&settings).unwrap()).unwrap();
    let mut expected: Value = serde_json::from_str(HAND_WRITTEN_SETTINGS).unwrap();
    expected["statusLine"] = json!({"type": "command", "command": "date"});
    expected["hooks"]["PostToolUse"] = json!([
        {"matcher": "*", "hooks": [{"type": "command", "command": "echo mine"}]}
    ]);
    assert_eq!(after, expected, "only the FailureMode commands are gone");
    assert_eq!(count_failuremode_claude_hooks(&settings, BINARY).unwrap(), 0);
}

#[test]
fn disconnect_claude_says_nothing_to_remove_and_writes_nothing() {
    let home = ScratchHome::new("disconnect-nothing");
    let settings = home.path.join("settings.json");

    let missing = disconnect_claude_settings(&settings, BINARY).unwrap();
    assert!(!missing.changed);
    assert!(missing.summary.starts_with("Nothing to remove"));
    assert!(!settings.exists());

    std::fs::write(&settings, HAND_WRITTEN_SETTINGS).unwrap();
    let before = snapshot(&home.path);
    let clean = disconnect_claude_settings(&settings, BINARY).unwrap();
    assert!(!clean.changed);
    assert!(clean.backup_path.is_none());
    assert!(clean.summary.starts_with("Nothing to remove"));
    assert_eq!(snapshot(&home.path), before, "no backup, no rewrite");

    // A file `connect` created from nothing goes back to an empty object.
    let fresh = home.path.join("fresh.json");
    connect_claude_settings(&fresh, BINARY, "http://127.0.0.1:1").unwrap();
    let result = disconnect_claude_settings(&fresh, BINARY).unwrap();
    assert_eq!(result.removed, 3);
    assert_eq!(std::fs::read_to_string(&fresh).unwrap(), "{}\n");
}

const HAND_WRITTEN_MCP: &str = r#"{ "mcpServers": {
    "crm":   { "command": "npx", "args": ["-y", "@acme/crm-mcp"], "env": {"REGION": "eu"} },
    "notes": { "command": "/opt/notes/server" }
  },
  "globalShortcut": "Ctrl+Space" }
"#;

#[test]
fn disconnect_mcp_is_the_reverse_of_connect_mcp() {
    let home = ScratchHome::new("disconnect-mcp");
    let config = home.path.join("claude_desktop_config.json");
    std::fs::write(&config, HAND_WRITTEN_MCP).unwrap();

    // Wrap one server and unwrap it by name: the file is exactly as before.
    connect_mcp_config(&config, "crm", BINARY, "http://127.0.0.1:1").unwrap();
    let result = disconnect_mcp_config(&config, Some("crm"), BINARY).unwrap();
    assert_eq!(result.removed, 1);
    assert!(result.backup_path.as_ref().unwrap().exists());
    assert_eq!(std::fs::read_to_string(&config).unwrap(), HAND_WRITTEN_MCP);

    // Wrap both, including the one that had no `args`, then unwrap everything at once
    // with the backups gone: the meaning is the same even though the bytes cannot be.
    connect_mcp_config(&config, "crm", BINARY, "http://127.0.0.1:1").unwrap();
    connect_mcp_config(&config, "notes", BINARY, "http://127.0.0.1:1").unwrap();
    for entry in std::fs::read_dir(&home.path).unwrap().flatten() {
        if entry.file_name().to_string_lossy().ends_with(".bak") {
            std::fs::remove_file(entry.path()).unwrap();
        }
    }
    let wrapped: Value = serde_json::from_str(&std::fs::read_to_string(&config).unwrap()).unwrap();
    assert_eq!(wrapped["mcpServers"]["notes"]["command"], BINARY);

    let result = disconnect_mcp_config(&config, None, BINARY).unwrap();
    assert_eq!(result.removed, 2);
    assert!(result.restored_from.is_none());
    let after: Value = serde_json::from_str(&std::fs::read_to_string(&config).unwrap()).unwrap();
    let original: Value = serde_json::from_str(HAND_WRITTEN_MCP).unwrap();
    assert_eq!(after, original);

    // Nothing left to undo.
    let before = snapshot(&home.path);
    let again = disconnect_mcp_config(&config, None, BINARY).unwrap();
    assert!(!again.changed);
    assert!(again.summary.starts_with("Nothing to remove"));
    let named = disconnect_mcp_config(&config, Some("crm"), BINARY).unwrap();
    assert!(named.summary.starts_with("Nothing to remove"));
    assert_eq!(snapshot(&home.path), before);
    assert!(disconnect_mcp_config(&config, Some("absent"), BINARY).is_err());
}

// ---------------------------------------------------------------------------------------
// Install and uninstall report what the service manager says
// ---------------------------------------------------------------------------------------

fn install_spec(home: &ScratchHome) -> DaemonInstallSpec {
    DaemonInstallSpec {
        binary_path: BINARY.to_string(),
        host: "127.0.0.1".to_string(),
        port: 4441,
        db_path: home.path.join("state.db").display().to_string(),
        department: "local".to_string(),
        sync_to: None,
        retention_days: 14,
        max_db_mb: 500,
        log_dir: home.path.join("logs"),
    }
}

#[test]
fn install_reports_a_service_that_did_not_load() {
    let home = ScratchHome::new("install");
    let service_file = home.path.join("test.service");

    let refusing = FakeController {
        load_fails_with: Some("Load failed: 5: Input/output error".to_string()),
        ..FakeController::default()
    };
    let outcome =
        install_daemon_with(&refusing, &install_spec(&home), Some(&service_file), false, true)
            .unwrap();
    assert!(!outcome.loaded);
    assert_eq!(
        outcome.load_error.as_deref(),
        Some("Load failed: 5: Input/output error")
    );
    assert!(service_file.exists(), "the service file is still written");

    let working = FakeController::default();
    let outcome =
        install_daemon_with(&working, &install_spec(&home), Some(&service_file), false, true)
            .unwrap();
    assert!(outcome.loaded);
    assert!(outcome.load_error.is_none());

    // Installing over a running service stops the old one before loading the new file.
    let outcome =
        install_daemon_with(&working, &install_spec(&home), Some(&service_file), false, true)
            .unwrap();
    assert!(outcome.loaded);
    assert_eq!(working.changes(), ["load", "unload", "load"]);

    // `--no-load` and `--dry-run` never reach the service manager.
    let untouched = FakeController::default();
    install_daemon_with(&untouched, &install_spec(&home), Some(&service_file), false, false)
        .unwrap();
    install_daemon_with(&untouched, &install_spec(&home), Some(&service_file), true, true).unwrap();
    assert!(untouched.calls().is_empty());
}

#[test]
fn uninstall_keeps_the_service_file_when_the_service_will_not_stop() {
    let home = ScratchHome::new("uninstall");
    let service_file = home.path.join("test.service");
    std::fs::write(&service_file, "service file").unwrap();

    let stuck = FakeController {
        loaded: Mutex::new(true),
        unload_fails_with: Some("Operation not permitted".to_string()),
        ..FakeController::default()
    };
    let outcome = uninstall_daemon_with(&stuck, Some(&service_file), true).unwrap();
    assert!(outcome.found && !outcome.removed);
    assert_eq!(outcome.unload_error.as_deref(), Some("Operation not permitted"));
    assert!(service_file.exists());

    let running = FakeController::running();
    let outcome = uninstall_daemon_with(&running, Some(&service_file), true).unwrap();
    assert!(outcome.removed && outcome.unload_error.is_none());
    assert!(!service_file.exists());
    assert_eq!(running.changes(), ["unload"]);

    let nothing = uninstall_daemon_with(&running, Some(&service_file), true).unwrap();
    assert!(!nothing.found && !nothing.removed);
}

// ---------------------------------------------------------------------------------------
// Install: what already answers at the address
// ---------------------------------------------------------------------------------------

/// A web server on `port` that is not FailureMode.
async fn not_failuremode_on(port: u16) -> JoinHandle<()> {
    let listener = TcpListener::bind(("127.0.0.1", port)).await.unwrap();
    let app = Router::new().route("/healthz", get(|| async { "hello" }));
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    })
}

fn install_spec_on(home: &ScratchHome, port: u16) -> DaemonInstallSpec {
    DaemonInstallSpec {
        port,
        ..install_spec(home)
    }
}

fn shown() -> InstallShown {
    InstallShown {
        database: "~/.failuremode/state.db".to_string(),
        log_folder: "~/.failuremode/logs".to_string(),
    }
}

#[tokio::test]
async fn install_tells_apart_what_already_answers_at_the_address() {
    let home = ScratchHome::new("install-address");
    let service_file = home.path.join("test.service");

    // A FailureMode companion, and no service installed: it was started by hand.
    let companion =
        FakeCompanion::start_on(TcpListener::bind("127.0.0.1:4831").await.unwrap(), StatusCode::CREATED)
            .await;
    let idle = FakeController::default();
    assert_eq!(
        check_install_address(&idle, &service_file, &companion.url).await,
        InstallAddress::StartedByHand {
            version: Some("9.9.9".to_string())
        }
    );
    // A service file that is not loaded does not make it the service either.
    std::fs::write(&service_file, "old").unwrap();
    assert!(matches!(
        check_install_address(&idle, &service_file, &companion.url).await,
        InstallAddress::StartedByHand { .. }
    ));
    // The installed service, loaded: that is the service itself, not a copy started by hand.
    let running = FakeController::running();
    assert_eq!(
        check_install_address(&running, &service_file, &companion.url).await,
        InstallAddress::InstalledService
    );
    assert_eq!(running.changes(), Vec::<String>::new(), "it only asks");

    // A web server that is not FailureMode.
    let other = not_failuremode_on(4832).await;
    assert_eq!(
        check_install_address(&idle, &service_file, "http://127.0.0.1:4832").await,
        InstallAddress::SomethingElse
    );
    other.abort();

    // A program that holds the port and never answers a web request.
    let silent_holder = std::net::TcpListener::bind("127.0.0.1:4833").unwrap();
    assert_eq!(
        check_install_address(&idle, &service_file, "http://127.0.0.1:4833").await,
        InstallAddress::SomethingElse
    );
    drop(silent_holder);

    // Nothing there.
    assert_eq!(
        check_install_address(&idle, &service_file, "http://127.0.0.1:4834").await,
        InstallAddress::Free
    );

    assert_eq!(companion_url("0.0.0.0", 4318), "http://127.0.0.1:4318");
    assert_eq!(companion_url("::1", 4318), "http://[::1]:4318");
}

#[tokio::test]
async fn install_says_what_is_true_about_the_service_afterwards() {
    let home = ScratchHome::new("install-report");
    let service_file = home.path.join("test.service");

    // A FailureMode started by hand holds the address: the service is still installed,
    // and the person is told it takes over later, with which database.
    let by_hand =
        FakeCompanion::start_on(TcpListener::bind("127.0.0.1:4835").await.unwrap(), StatusCode::CREATED)
            .await;
    let controller = FakeController::default();
    let report = install_service(
        &controller,
        &install_spec_on(&home, 4835),
        Some(&service_file),
        true,
        quick(),
        &shown(),
    )
    .await
    .unwrap();
    assert!(report.ok, "{}", report.message);
    assert!(service_file.exists());
    assert_eq!(controller.changes(), ["load"]);
    assert_eq!(
        report.message,
        "FailureMode is already running at http://127.0.0.1:4835 (version 9.9.9), started by hand, not by the background service.\n\
         The background service is installed. It cannot use that address while the other copy runs. It takes over by itself when that copy stops.\n\
         The background service will use the database at ~/.failuremode/state.db.\n\
         If you started the running copy with its own --db or --port, stop it (Ctrl-C in its terminal), then run failuremode install again with the same --db and --port.\n\
         To open the dashboard: failuremode open --server http://127.0.0.1:4835"
    );
    drop(by_hand);

    // Another program holds the address: the service cannot start there.
    std::fs::remove_file(&service_file).unwrap();
    let other = not_failuremode_on(4836).await;
    let report = install_service(
        &FakeController::default(),
        &install_spec_on(&home, 4836),
        Some(&service_file),
        true,
        quick(),
        &shown(),
    )
    .await
    .unwrap();
    other.abort();
    assert!(!report.ok);
    assert_eq!(report.address, Some(InstallAddress::SomethingElse));
    assert!(report
        .message
        .starts_with("Another program, not FailureMode, is using http://127.0.0.1:4836."));
    assert!(report.message.contains("--port"), "{}", report.message);

    // Nothing was there, the service loads, and nothing ever answers.
    std::fs::remove_file(&service_file).unwrap();
    let report = install_service(
        &FakeController::default(),
        &install_spec_on(&home, 4837),
        Some(&service_file),
        true,
        quick(),
        &shown(),
    )
    .await
    .unwrap();
    assert!(!report.ok);
    assert_eq!(report.address, Some(InstallAddress::Free));
    assert_eq!(
        report.message,
        "The background service is installed and loaded, but FailureMode did not answer at http://127.0.0.1:4837 within 1 second.\n\
         The reason is usually in the log folder: ~/.failuremode/logs\n\
         To see how it is doing: failuremode status"
    );

    // Installing again over the running service: it is stopped, loaded again, and answers.
    let service = FakeCompanion::start_on(
        TcpListener::bind("127.0.0.1:4838").await.unwrap(),
        StatusCode::CREATED,
    )
    .await;
    let running = FakeController::running();
    let report = install_service(
        &running,
        &install_spec_on(&home, 4838),
        Some(&service_file),
        true,
        quick(),
        &shown(),
    )
    .await
    .unwrap();
    assert!(report.ok, "{}", report.message);
    assert_eq!(report.address, Some(InstallAddress::InstalledService));
    assert_eq!(running.changes(), ["unload", "load"]);
    assert_eq!(
        report.message,
        "FailureMode is running in the background at http://127.0.0.1:4838 (version 9.9.9). It starts by itself when you log in.\n\
         To see how it is doing: failuremode status\n\
         To open the dashboard: failuremode open --server http://127.0.0.1:4838"
    );
    drop(service);

    // `--no-load` asks nothing and touches nothing.
    let untouched = FakeController::default();
    let report = install_service(
        &untouched,
        &install_spec_on(&home, 4839),
        Some(&service_file),
        false,
        quick(),
        &shown(),
    )
    .await
    .unwrap();
    assert!(report.ok);
    assert_eq!(report.address, None);
    assert!(untouched.calls().is_empty());
    assert!(report.message.contains("--no-load"));
}

#[tokio::test]
async fn reinstall_does_not_call_a_copy_started_by_hand_the_running_service() {
    let home = ScratchHome::new("reinstall-by-hand");
    let service_file = home.path.join("test.service");
    std::fs::write(&service_file, "old").unwrap();

    // The installed service keeps crashing, and the operating system still lists it as
    // loaded. A copy started by hand holds the address and keeps answering with the same
    // process id while the service is stopped and started again.
    let by_hand_pid = Arc::new(AtomicU32::new(4242));
    let (url, by_hand) = companion_with_pid(Arc::clone(&by_hand_pid)).await;
    let port: u16 = url.rsplit(':').next().unwrap().parse().unwrap();
    let crash_looping = FakeController::running();
    let report = install_service(
        &crash_looping,
        &install_spec_on(&home, port),
        Some(&service_file),
        true,
        quick(),
        &shown(),
    )
    .await
    .unwrap();
    assert_eq!(crash_looping.changes(), ["unload", "load"]);
    assert!(!report.ok, "{}", report.message);
    assert_eq!(
        report.message,
        format!(
            "The background service is installed, but it is not what answers at {url}.\n\
             FailureMode answers there (version 9.9.9), but it is a copy started another way, such as by hand in a terminal: it kept answering while the background service was stopped and started again.\n\
             The background service cannot use that address while the other copy runs. It takes over by itself when that copy stops.\n\
             Next: stop the other copy (Ctrl-C in its terminal), then check with: failuremode status"
        )
    );
    by_hand.abort();

    // The real service: every load starts a new process, so a new process id answers.
    let service_pid = Arc::new(AtomicU32::new(500));
    let (url, service) = companion_with_pid(Arc::clone(&service_pid)).await;
    let port: u16 = url.rsplit(':').next().unwrap().parse().unwrap();
    let restarted = FakeController {
        service_pid: Some(Arc::clone(&service_pid)),
        ..FakeController::running()
    };
    let report = install_service(
        &restarted,
        &install_spec_on(&home, port),
        Some(&service_file),
        true,
        quick(),
        &shown(),
    )
    .await
    .unwrap();
    assert!(report.ok, "{}", report.message);
    assert!(
        report.message.starts_with(&format!("FailureMode is running in the background at {url}")),
        "{}",
        report.message
    );
    service.abort();
}

// ---------------------------------------------------------------------------------------
// Stop and start
// ---------------------------------------------------------------------------------------

#[tokio::test]
async fn stop_and_start_without_a_service_never_touch_the_service_manager() {
    let home = ScratchHome::new("no-service");
    let locations = home.locations();
    let controller = FakeController::running();
    let silent = silent_address().await;

    let stopped = stop_service(&locations, &controller, &silent, quick()).await;
    assert!(stopped.ok);
    assert!(!stopped.service_installed);
    assert!(stopped.message.contains("No background service is installed"));
    assert!(stopped.message.contains("not running"));

    // A companion started by hand keeps running: the person is told how to stop it.
    let companion = FakeCompanion::start().await;
    let stopped = stop_service(&locations, &controller, &companion.url, quick()).await;
    assert!(!stopped.ok, "something still answers, so this is not a success");
    assert!(stopped.companion_answers);
    assert!(stopped.message.contains("Ctrl-C"));

    let started = start_service(&locations, &controller, &silent, quick()).await;
    assert!(!started.ok);
    assert!(started.message.contains("nothing to start"));
    assert!(started.message.contains("failuremode install"));

    assert!(
        controller.calls().is_empty(),
        "no service file means no call at all: {:?}",
        controller.calls()
    );
}

#[tokio::test]
async fn stop_reports_what_is_true_afterwards() {
    let home = ScratchHome::new("stop");
    let locations = fill_home(&home);
    let silent = silent_address().await;

    let controller = FakeController::running();
    let report = stop_service(&locations, &controller, &silent, quick()).await;
    assert!(report.ok, "{}", report.message);
    assert_eq!(report.service_loaded, Some(false));
    assert!(report.message.starts_with("Stopped."));
    assert!(report.message.contains("failuremode start"));
    assert!(locations.service_file.exists(), "stop keeps the service installed");
    assert_eq!(controller.changes(), ["unload"]);

    // Stopping it again changes nothing and says so.
    let again = stop_service(&locations, &controller, &silent, quick()).await;
    assert!(again.ok);
    assert!(again.message.contains("already stopped"));
    assert_eq!(controller.changes(), ["unload"]);

    // The service manager refuses.
    let stuck = FakeController {
        loaded: Mutex::new(true),
        unload_fails_with: Some("Operation not permitted".to_string()),
        ..FakeController::default()
    };
    let companion = FakeCompanion::start().await;
    let report = stop_service(&locations, &stuck, &companion.url, quick()).await;
    assert!(!report.ok);
    assert_eq!(report.error.as_deref(), Some("Operation not permitted"));
    assert_eq!(report.service_loaded, Some(true));
    assert!(report.companion_answers);
    assert!(report.message.contains("could not be stopped"));
    assert!(report.message.contains("Operation not permitted"));
    assert!(report.message.contains("still answers"));

    // The service stops, but another copy still answers on the port.
    let controller = FakeController::running();
    let report = stop_service(&locations, &controller, &companion.url, quick()).await;
    assert!(!report.ok);
    assert_eq!(report.service_loaded, Some(false));
    assert!(report.message.contains("something still answers"));
    assert!(report.message.contains("Ctrl-C"));
}

#[tokio::test]
async fn start_reports_what_is_true_afterwards() {
    let home = ScratchHome::new("start");
    let locations = fill_home(&home);
    let companion = FakeCompanion::start().await;

    let controller = FakeController::default();
    let report = start_service(&locations, &controller, &companion.url, quick()).await;
    assert!(report.ok, "{}", report.message);
    assert!(report.message.starts_with("Started."));
    assert!(report.message.contains("version 9.9.9"));
    // The last line says how to see it. The stand-in is never on the default port, so the
    // command names the address.
    let open_line = format!("To open the dashboard: failuremode open --server {}", companion.url);
    assert!(report.message.ends_with(&format!("\n{open_line}")), "{}", report.message);
    assert_eq!(controller.changes(), ["load"]);

    let again = start_service(&locations, &controller, &companion.url, quick()).await;
    assert!(again.ok);
    assert!(again.message.contains("already running"));
    assert!(again.message.ends_with(&format!("\n{open_line}")), "{}", again.message);
    assert_eq!(controller.changes(), ["load"], "a running service is not loaded twice");

    // The service manager refuses.
    let refusing = FakeController {
        load_fails_with: Some("Load failed: 5: Input/output error".to_string()),
        ..FakeController::default()
    };
    let silent = silent_address().await;
    let report = start_service(&locations, &refusing, &silent, quick()).await;
    assert!(!report.ok);
    assert_eq!(report.service_loaded, Some(false));
    assert!(report.message.contains("could not be started"));
    assert!(report.message.contains("Load failed: 5"));
    assert!(!report.message.contains("failuremode open"), "{}", report.message);

    // The service loads, but FailureMode never answers.
    let controller = FakeController::default();
    let report = start_service(&locations, &controller, &silent, quick()).await;
    assert!(!report.ok);
    assert_eq!(report.service_loaded, Some(true));
    assert!(!report.companion_answers);
    assert!(report.message.contains("does not answer"));
    assert!(report.message.contains("log"));
    assert!(!report.message.contains("failuremode open"), "{}", report.message);
}

// ---------------------------------------------------------------------------------------
// Remove
// ---------------------------------------------------------------------------------------

#[tokio::test]
async fn remove_dry_run_prints_the_plan_and_changes_nothing() {
    let home = ScratchHome::new("remove-dry");
    let locations = fill_home(&home);
    let controller = FakeController::running();
    let silent = silent_address().await;
    let before = snapshot(&home.path);

    for delete_data in [false, true] {
        let report =
            remove_everything(&locations, &controller, &remove_options(&silent, true, delete_data))
                .await;
        assert!(report.dry_run && report.ok);
        assert_eq!(status_of(&report, "Background service"), ItemStatus::WouldRemove);
        assert_eq!(status_of(&report, "Claude Code hooks"), ItemStatus::WouldRemove);
        assert_eq!(status_of(&report, "Settings"), ItemStatus::WouldRemove);
        assert_eq!(status_of(&report, "Claude backups"), ItemStatus::WouldKeep);
        assert_eq!(
            status_of(&report, "Data"),
            if delete_data { ItemStatus::WouldRemove } else { ItemStatus::WouldKeep }
        );
        let text = render_remove(&report);
        assert!(text.starts_with("Dry run: nothing was changed."));
        assert!(text.contains("~/.failuremode"));
    }

    assert_eq!(snapshot(&home.path), before, "a dry run writes and deletes nothing");
    assert!(controller.changes().is_empty(), "a dry run stops nothing");
}

#[tokio::test]
async fn remove_takes_everything_out_and_keeps_the_data_by_default() {
    let home = ScratchHome::new("remove-keep");
    let locations = fill_home(&home);
    let controller = FakeController::running();
    let silent = silent_address().await;

    let report =
        remove_everything(&locations, &controller, &remove_options(&silent, false, false)).await;
    assert!(report.ok, "{}", render_remove(&report));
    assert_eq!(status_of(&report, "Background service"), ItemStatus::Removed);
    assert_eq!(status_of(&report, "Claude Code hooks"), ItemStatus::Removed);
    assert_eq!(status_of(&report, "Settings"), ItemStatus::Removed);
    assert_eq!(status_of(&report, "Data"), ItemStatus::Kept);
    let order: Vec<&str> = report.items.iter().map(|i| i.name.as_str()).collect();
    assert_eq!(
        order,
        ["Background service", "Claude Code hooks", "Claude backups", "Settings", "Data"]
    );
    assert_eq!(status_of(&report, "Claude backups"), ItemStatus::Kept);

    assert_eq!(controller.changes(), ["unload"]);
    assert!(!locations.service_file.exists());
    assert!(!locations.config_dir.exists());
    assert!(locations.data_dir.join("state.db").exists(), "data is kept");
    assert_eq!(
        std::fs::read_to_string(&locations.claude_settings).unwrap(),
        "{\"theme\": \"dark\"}\n",
        "the Claude settings are back to what they were"
    );

    let text = render_remove(&report);
    assert!(text.starts_with("FailureMode was taken off this computer."));
    assert!(text.contains("kept"));
    assert!(text.contains("failuremode remove --delete-data"));
    assert!(text.contains(&format!("rm {BINARY}")));
    assert!(text.contains("claude plugin uninstall failuremode"));
    for variable in ["ANTHROPIC_BASE_URL", "OPENAI_BASE_URL", "XAI_BASE_URL"] {
        assert!(text.contains(variable));
    }
    assert!(text.contains("settings.json.failuremode*.bak"), "{text}");

    // Running it again finds nothing, and still succeeds.
    let again =
        remove_everything(&locations, &controller, &remove_options(&silent, false, false)).await;
    assert!(again.ok);
    assert_eq!(status_of(&again, "Background service"), ItemStatus::NotFound);
    assert_eq!(status_of(&again, "Claude Code hooks"), ItemStatus::NotFound);
    assert_eq!(status_of(&again, "Settings"), ItemStatus::NotFound);
    assert_eq!(status_of(&again, "Data"), ItemStatus::Kept);
    assert_eq!(controller.changes(), ["unload"]);

    // With the kept things deleted by hand, there is nothing left to find.
    std::fs::remove_dir_all(&locations.data_dir).unwrap();
    for entry in std::fs::read_dir(locations.claude_settings.parent().unwrap()).unwrap().flatten() {
        if entry.file_name().to_string_lossy().ends_with(".bak") {
            std::fs::remove_file(entry.path()).unwrap();
        }
    }
    let empty =
        remove_everything(&locations, &controller, &remove_options(&silent, false, true)).await;
    assert!(empty.ok);
    assert!(empty.items.iter().all(|i| i.status == ItemStatus::NotFound));
    assert!(render_remove(&empty).starts_with("There was nothing to remove."));
}

#[tokio::test]
async fn remove_with_delete_data_deletes_the_data_folder() {
    let home = ScratchHome::new("remove-data");
    let locations = fill_home(&home);
    let controller = FakeController::running();
    let silent = silent_address().await;

    let report =
        remove_everything(&locations, &controller, &remove_options(&silent, false, true)).await;
    assert!(report.ok, "{}", render_remove(&report));
    assert_eq!(status_of(&report, "Data"), ItemStatus::Removed);
    assert!(!locations.data_dir.exists());
    assert!(!locations.config_dir.exists());
    assert!(!locations.service_file.exists());
}

#[tokio::test]
async fn remove_marks_what_failed_and_never_deletes_data_under_a_running_companion() {
    let home = ScratchHome::new("remove-failed");
    let locations = fill_home(&home);
    let companion = FakeCompanion::start().await;
    let stuck = FakeController {
        loaded: Mutex::new(true),
        unload_fails_with: Some("Operation not permitted".to_string()),
        ..FakeController::default()
    };

    let report =
        remove_everything(&locations, &stuck, &remove_options(&companion.url, false, true)).await;
    assert!(!report.ok);
    assert_eq!(status_of(&report, "Background service"), ItemStatus::Failed);
    assert_eq!(status_of(&report, "Claude Code hooks"), ItemStatus::Removed);
    assert_eq!(status_of(&report, "Settings"), ItemStatus::Removed);
    assert_eq!(status_of(&report, "Data"), ItemStatus::Failed);
    assert!(locations.service_file.exists(), "a service that will not stop keeps its file");
    assert!(locations.data_dir.join("state.db").exists());

    let text = render_remove(&report);
    assert!(text.starts_with("FailureMode was only partly removed."));
    assert!(text.contains("Operation not permitted"));
    assert!(text.contains("a companion still answers"));
    assert!(text.contains("Ctrl-C"));
}

#[test]
fn remove_asks_first_and_asks_again_about_the_data() {
    let home = ScratchHome::new("remove-ask");
    let locations = fill_home(&home);
    let ask = |answers: &str, delete_data_flag: bool| {
        let mut shown = Vec::new();
        let consent = confirm_removal(
            &mut answers.as_bytes(),
            &mut shown,
            &locations,
            delete_data_flag,
        )
        .unwrap();
        (consent, String::from_utf8(shown).unwrap())
    };

    let (consent, shown) = ask("n\n", false);
    assert!(!consent.proceed && !consent.delete_data);
    assert!(!shown.contains("Delete the data too?"));

    let (consent, shown) = ask("y\n\n", false);
    assert!(consent.proceed && !consent.delete_data, "Enter alone means no");
    assert!(shown.contains("~/.failuremode"), "the folder is named: {shown}");
    assert!(shown.contains("4 KB"), "and its size: {shown}");
    assert!(shown.contains("cannot be undone"));

    let (consent, _) = ask("yes\nY\n", false);
    assert!(consent.proceed && consent.delete_data);

    let (consent, shown) = ask("y\n", true);
    assert!(consent.proceed && consent.delete_data);
    assert!(!shown.contains("Delete the data too?"), "the flag already answered");

    let (consent, _) = ask("", false);
    assert!(!consent.proceed, "no answer means no");
}

// ---------------------------------------------------------------------------------------
// Status
// ---------------------------------------------------------------------------------------

#[tokio::test]
async fn status_reads_every_part_and_suggests_the_next_step() {
    let home = ScratchHome::new("status");
    let locations = home.locations();
    let silent = silent_address().await;
    let now = Utc::now();

    // A computer with nothing set up.
    let nothing = FakeController::default();
    let report = gather_status(StatusInputs {
        locations: &locations,
        controller: &nothing,
        server_url: &silent,
        binary_path: BINARY,
        hub_url_from_env: None,
        now,
    })
    .await;
    assert!(nothing.calls().is_empty(), "no service file means no call");
    let text = render_status(&report, &locations, now);
    assert!(text.contains("not running (nothing answers at"), "{text}");
    assert!(text.contains("Capture       on"), "{text}");
    assert!(text.contains("Service       not installed"), "{text}");
    assert!(text.contains("not connected (~/.claude/settings.json does not exist)"), "{text}");
    assert!(text.contains("Team hub      not set up"), "{text}");
    assert!(text.contains("~/.failuremode (nothing there yet)"), "{text}");
    assert!(text.contains("Undelivered   none"), "{text}");
    assert!(text.contains("failuremode local"), "{text}");
    assert!(text.contains("failuremode install"), "{text}");
    assert!(!text.contains(&home.path.display().to_string()), "paths are shown from ~");
    assert!(!text.contains("failuremode open"), "nothing to open when nothing runs:\n{text}");

    // Hooks that name a program that is not there are in the file, and are not a connection.
    fill_home(&home);
    let report = gather_status(StatusInputs {
        locations: &locations,
        controller: &nothing,
        server_url: &silent,
        binary_path: BINARY,
        hub_url_from_env: None,
        now,
    })
    .await;
    assert!(!report.claude_code.connected);
    assert_eq!(report.claude_code.hooks, 3);
    let text = render_status(&report, &locations, now);
    assert!(
        text.contains("Claude Code   not connected: FailureMode's hooks are in ~/.claude/settings.json but will not run: the program /usr/local/bin/failuremode is not there"),
        "{text}"
    );
    assert!(
        report.next_steps.iter().any(|s| s.command == "failuremode connect claude"
            && s.why == "repair the Claude Code hooks"),
        "{:?}",
        report.next_steps
    );

    // Everything set up, capture paused, a hub configured, and two runs waiting.
    std::fs::write(&locations.claude_settings, "{\"theme\": \"dark\"}\n").unwrap();
    let program = connect_with_a_program_that_exists(&home, &locations);
    std::fs::write(
        locations.config_file(),
        "hub_url = \"https://someone:hunter2@hub.example.com/team?token=abc\"\nenroll_token = \"fm_enroll_secret\"\n",
    )
    .unwrap();
    pause_capture(
        &locations.pause_file(),
        Some(Duration::minutes(30)),
        Some("client call".to_string()),
        now,
    )
    .unwrap();
    let paths = locations.hook_paths();
    play_session("down-1", &silent, &paths).await;
    play_session("down-2", &silent, &paths).await;

    let companion = FakeCompanion::start().await;
    let running = FakeController::running();
    let report = gather_status(StatusInputs {
        locations: &locations,
        controller: &running,
        server_url: &companion.url,
        binary_path: &program,
        hub_url_from_env: None,
        now,
    })
    .await;
    assert!(report.companion.running);
    assert!(report.capture.paused);
    assert_eq!(report.service.loaded, Some(true));
    assert_eq!(report.claude_code.hooks, 3);
    assert_eq!(report.hook_delivery.record.undelivered_count, 2);
    assert!(report.data.size_bytes >= 4096);

    let text = render_status(&report, &locations, now);
    assert!(text.contains("running at"), "{text}");
    assert!(text.contains("paused until"), "{text}");
    assert!(text.contains("Reason: client call"), "{text}");
    assert!(text.contains("installed and running"), "{text}");
    assert!(text.contains("connected (3 hooks in ~/.claude/settings.json)"), "{text}");
    assert!(text.contains("https://hub.example.com (set in ~/.config/failuremode/config.toml)"), "{text}");
    assert!(text.contains("2 runs waiting"), "{text}");
    assert!(text.contains("connection refused"), "{text}");
    assert!(text.contains("~/.failuremode/undelivered"), "{text}");
    assert!(text.contains("failuremode resume"), "{text}");
    // The last line says how to see it, at the address the companion was found on.
    assert!(
        text.trim_end().ends_with(&format!(
            "\nTo open the dashboard: failuremode open --server {}",
            companion.url
        )),
        "{text}"
    );

    // Nothing secret reaches the screen or the JSON.
    let as_json = serde_json::to_string(&report).unwrap();
    for secret in ["hunter2", "someone", "token=abc", "fm_enroll_secret"] {
        assert!(!text.contains(secret), "{secret} on screen");
        assert!(!as_json.contains(secret), "{secret} in JSON");
    }
    assert!(running.changes().is_empty(), "status changes nothing");
}

// ---------------------------------------------------------------------------------------
// Status and doctor agree with the companion, and know about the plugin
// ---------------------------------------------------------------------------------------

/// A real companion on a free port whose pause switch is the scratch home's pause file.
async fn real_companion(pause_file: &Path) -> (String, JoinHandle<()>) {
    let store = Arc::new(fm_store::SqliteStore::in_memory().await.expect("sqlite"));
    let mut state = fm_server::AppState::local(store);
    state.capture_pause = fm_server::capture_pause::CapturePause::at(pause_file);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let router = fm_server::build_router(state);
    let handle = tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            router.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await;
    });
    (url, handle)
}

#[tokio::test]
async fn status_and_doctor_show_the_pause_the_companion_is_honouring() {
    use fm_server::doctor::{run_doctor_with, CheckStatus, DoctorInputs, Overall};

    let home = ScratchHome::new("status-paused");
    let locations = home.locations();
    // The way FailureMode itself makes this folder: for the owner only.
    fm_capture::private_fs::create_private_dir_all(&locations.data_dir).unwrap();
    let pause_file = locations.pause_file();
    let (url, server) = real_companion(&pause_file).await;
    let controller = FakeController::default();
    let client = reqwest::Client::new();

    let doctor = |url: String| {
        let locations = locations.clone();
        async move {
            run_doctor_with(DoctorInputs {
                server_url: &url,
                db_path: ":memory:",
                claude_settings_path: &locations.claude_settings,
                config_path: Some(&locations.config_file()),
                max_db_mb: 500,
                data_dir: Some(&locations.data_dir),
                service_file: None,
                times: fm_server::doctor::TimeStyle::Local,
                sync_to: None,
                sync_key: None,
            })
            .await
        }
    };

    // Nothing paused, nothing wrong: doctor may say healthy.
    let report = doctor(url.clone()).await;
    assert_eq!(report.overall, Overall::Healthy, "{report:?}");
    assert_eq!(report.overall_line(), "Overall status: HEALTHY");

    // Paused from the command line. Two runs arrive at the companion.
    let now = Utc::now();
    pause_capture(&pause_file, Some(Duration::minutes(45)), Some("client call".to_string()), now).unwrap();
    for _ in 0..2 {
        let run = fm_core::UnredactedRun::new(fm_core::RunIdentity::local("local", "alex", "an-agent"));
        let resp = client.post(format!("{url}/v1/runs")).json(&run).send().await.unwrap();
        assert_eq!(resp.status(), reqwest::StatusCode::CREATED);
    }

    let status = gather_status(StatusInputs {
        locations: &locations,
        controller: &controller,
        server_url: &url,
        binary_path: BINARY,
        hub_url_from_env: None,
        now,
    })
    .await;
    assert!(status.capture.paused);
    assert_eq!(status.capture.not_recorded, 2);
    assert_eq!(status.companion.capture_paused, Some(true));
    assert_eq!(status.capture.companion_disagrees, None, "the companion honours the file");
    let text = render_status(&status, &locations, now);
    assert!(text.contains("Capture       paused until"), "{text}");
    assert!(
        text.contains("Reason: client call. 2 runs arrived and were not recorded"),
        "{text}"
    );
    assert!(!text.contains("Warning:"), "{text}");

    // Doctor says the same, and does not call the whole thing healthy.
    let report = doctor(url.clone()).await;
    let capture = report.checks.iter().find(|c| c.name == "capture").expect("capture check");
    assert_eq!(capture.status, CheckStatus::Warn);
    assert!(capture.detail.starts_with("Capture is paused until "), "{}", capture.detail);
    assert!(
        capture.detail.ends_with(
            "Reason: client call. 2 runs arrived and were not recorded. To record again, run `failuremode resume`."
        ),
        "{}",
        capture.detail
    );
    assert!(!report.healthy);
    assert!(!report.has_failures(), "a pause is not a failure: the exit code stays 0");
    assert_eq!(
        report.overall_line(),
        "Overall status: NEEDS ATTENTION: 1 check needs a look (capture). See the lines marked [WARN]."
    );

    // Resumed: both are back to normal.
    resume_capture(&pause_file, Utc::now()).unwrap();
    let report = doctor(url.clone()).await;
    assert_eq!(report.overall, Overall::Healthy, "{report:?}");
    server.abort();

    // A companion that does not honour the pause file is called out by both.
    pause_capture(&pause_file, None, None, now).unwrap();
    let old = FakeCompanion::start().await;
    let status = gather_status(StatusInputs {
        locations: &locations,
        controller: &controller,
        server_url: &old.url,
        binary_path: BINARY,
        hub_url_from_env: None,
        now,
    })
    .await;
    let text = render_status(&status, &locations, now);
    assert!(
        text.contains("paused until you run `failuremode resume`. No runs have arrived since"),
        "{text}"
    );
    assert!(
        text.contains(&format!(
            "Warning: the companion at {} is an older version that keeps recording what is sent to it. Restart it with this version of FailureMode.",
            old.url
        )),
        "{text}"
    );
    let report = doctor(old.url.clone()).await;
    let capture = report.checks.iter().find(|c| c.name == "capture").unwrap();
    assert_eq!(capture.status, CheckStatus::Warn);
    assert!(capture.detail.contains("is an older version that keeps recording"), "{}", capture.detail);
}

#[tokio::test]
async fn status_knows_the_plugin_and_warns_when_claude_code_is_connected_twice() {
    let home = ScratchHome::new("status-plugin");
    let locations = home.locations();
    let companion = FakeCompanion::start().await;
    let silent = companion.url.clone();
    let controller = FakeController::default();
    let now = Utc::now();
    std::fs::create_dir_all(locations.claude_settings.parent().unwrap()).unwrap();

    let status = |locations: Locations| {
        let silent = silent.clone();
        let controller = &controller;
        async move {
            let report = gather_status(StatusInputs {
                locations: &locations,
                controller,
                server_url: &silent,
                binary_path: BINARY,
                hub_url_from_env: None,
                now,
            })
            .await;
            let text = render_status(&report, &locations, now);
            (report, text)
        }
    };

    // The plugin alone: connected, and never told to run `connect claude`.
    std::fs::write(
        &locations.claude_settings,
        r#"{"enabledPlugins": {"failuremode@failuremode": true, "formatter@tools": true}}"#,
    )
    .unwrap();
    let (report, text) = status(locations.clone()).await;
    assert!(report.claude_code.connected);
    assert_eq!(report.claude_code.hooks, 0);
    assert_eq!(report.claude_code.plugin.as_deref(), Some("failuremode@failuremode"));
    assert!(!report.claude_code.connected_twice);
    assert!(
        text.contains("Claude Code   connected (the FailureMode plugin for Claude Code is turned on in ~/.claude/settings.json)"),
        "{text}"
    );
    assert!(!text.contains("failuremode connect claude"), "{text}");

    // The plugin and the hooks from `connect claude`: every run would be recorded twice.
    connect_with_a_program_that_exists(&home, &locations);
    let (report, text) = status(locations.clone()).await;
    assert!(report.claude_code.connected_twice);
    assert_eq!(report.claude_code.hooks, 3);
    assert!(
        text.contains("Claude Code   connected twice, so every run is recorded twice (3 hooks in ~/.claude/settings.json and the FailureMode plugin). Run `failuremode disconnect claude` to keep only the plugin"),
        "{text}"
    );
    assert!(
        report.next_steps.iter().any(|s| s.command == "failuremode disconnect claude"),
        "{:?}",
        report.next_steps
    );

    // The fix it names works, and leaves the plugin alone.
    disconnect_claude_settings(&locations.claude_settings, BINARY).unwrap();
    let (report, text) = status(locations.clone()).await;
    assert!(!report.claude_code.connected_twice);
    assert_eq!(report.claude_code.plugin.as_deref(), Some("failuremode@failuremode"));
    assert!(text.contains("connected (the FailureMode plugin"), "{text}");

    // The plugin turned off is not a connection, and the hint names both ways.
    std::fs::write(
        &locations.claude_settings,
        r#"{"enabledPlugins": {"failuremode@failuremode": false}}"#,
    )
    .unwrap();
    let (report, text) = status(locations.clone()).await;
    assert!(!report.claude_code.connected);
    assert!(
        text.contains("Claude Code   not connected (no FailureMode hooks or plugin in ~/.claude/settings.json)"),
        "{text}"
    );
    let hint = report
        .next_steps
        .iter()
        .find(|s| s.command == "failuremode connect claude")
        .expect("a hint to connect");
    assert_eq!(hint.why, "let FailureMode watch Claude Code (or use the plugin, never both)");
}

// ---------------------------------------------------------------------------------------
// What a first-time user is told: no quiet starts, no "all is well" beside a problem
// ---------------------------------------------------------------------------------------

/// A stand-in companion whose `/healthz` says exactly what the test gives it.
async fn companion_saying(health: Value) -> (String, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new().route(
        "/healthz",
        get(move || {
            let health = health.clone();
            async move { Json(health) }
        }),
    );
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (url, handle)
}

#[tokio::test]
async fn status_shows_what_the_running_companion_is_failing_to_do() {
    let home = ScratchHome::new("status-problems");
    let locations = home.locations();
    let controller = FakeController::default();
    let now = Utc::now();
    let (url, server) = companion_saying(json!({
        "status": "ok",
        "version": env!("CARGO_PKG_VERSION"),
        "mode": "local",
        "sync_enabled": true,
        "capture_paused": false,
        "system_problem_count": 1,
        "system_problems": [{
            "code": "hub_sync",
            "message": "Runs are not reaching the hub.",
            "next_step": "Check the hub address and sync key, and that the hub is running.",
            "first_seen": "2026-03-01T15:04:00Z",
            "last_seen": "2026-03-01T15:09:00Z",
            "detail": "HTTP 401",
            "count": 3
        }]
    }))
    .await;

    let report = gather_status(StatusInputs {
        locations: &locations,
        controller: &controller,
        server_url: &url,
        binary_path: BINARY,
        hub_url_from_env: None,
        now,
    })
    .await;
    let text = render_status(&report, &locations, now);
    assert!(
        text.contains("Problem       Runs are not reaching the hub: HTTP 401. Check the hub address and sync key, and that the hub is running\n"),
        "{text}"
    );
    // A hub given with `--sync-to` is in no file, and must not read as "not set up".
    assert!(!text.contains("Team hub      not set up"), "{text}");
    assert!(
        text.contains(&format!(
            "Team hub      the companion at {url} sends its runs to a hub (set when it was started, not in ~/.config/failuremode/config.toml)"
        )),
        "{text}"
    );
    assert!(
        report.next_steps.iter().any(|s| s.command == "failuremode doctor"),
        "{:?}",
        report.next_steps
    );
    // The reason is on the same line, so nobody has to run a second command to learn it.
    assert!(text.contains("HTTP 401"), "{text}");
    let doctor = fm_server::doctor::run_doctor_with(fm_server::doctor::DoctorInputs {
        server_url: &url,
        db_path: ":memory:",
        claude_settings_path: &locations.claude_settings,
        config_path: Some(&locations.config_file()),
        max_db_mb: 500,
        data_dir: Some(&locations.data_dir),
        service_file: None,
        times: fm_server::doctor::TimeStyle::Local,
        sync_to: None,
        sync_key: None,
    })
    .await;
    let hub = doctor.checks.iter().find(|c| c.name == "config_and_hub_sync").expect("hub check");
    assert!(!hub.detail.contains("no Hub sync URL configured"), "{}", hub.detail);
    assert!(hub.detail.contains("set when it was started (`--sync-to`)"), "{}", hub.detail);
    let problems = doctor.checks.iter().find(|c| c.name == "system_problems").expect("problems");
    assert!(problems.detail.contains("HTTP 401"), "{}", problems.detail);
    server.abort();

    // A companion with nothing wrong adds no line.
    let (url, server) = companion_saying(json!({
        "status": "ok",
        "version": env!("CARGO_PKG_VERSION"),
        "mode": "local",
        "sync_enabled": false,
        "system_problems": []
    }))
    .await;
    let report = gather_status(StatusInputs {
        locations: &locations,
        controller: &controller,
        server_url: &url,
        binary_path: BINARY,
        hub_url_from_env: None,
        now,
    })
    .await;
    let text = render_status(&report, &locations, now);
    assert!(!text.contains("Problem"), "{text}");
    assert!(text.contains("Team hub      not set up"), "{text}");
    server.abort();
}

#[tokio::test]
async fn remove_says_so_when_a_companion_is_still_running_afterwards() {
    let home = ScratchHome::new("remove-still-running");
    let locations = fill_home(&home);
    let companion = FakeCompanion::start().await;
    let controller = FakeController::running();

    let report =
        remove_everything(&locations, &controller, &remove_options(&companion.url, false, false))
            .await;
    assert!(report.ok, "{}", render_remove(&report));
    assert!(report.companion_still_answers);
    let text = render_remove(&report);
    assert!(
        text.starts_with("FailureMode was taken off this computer, but a companion is still running."),
        "{text}"
    );
    assert!(text.contains(&format!("1. A companion still answers at {}", companion.url)), "{text}");
}

#[tokio::test(flavor = "multi_thread")]
async fn connect_says_what_to_do_next_and_only_when_something_changed() {
    let home = ScratchHome::new("connect-next-step");
    let settings = home.path.join("claude-settings.json");
    let settings_arg = settings.display().to_string();
    let args = [
        "connect",
        "claude",
        "--settings-path",
        settings_arg.as_str(),
        "--server",
        "http://127.0.0.1:1",
    ];

    let (ok, out) = run_program(&home.path, &args, None).await;
    assert!(ok, "{out}");
    assert!(out.contains("Restart Claude Code so it picks up the hooks."), "{out}");
    assert!(
        out.lines().any(|line| line == "To see that it is connected: failuremode status"),
        "the second hint starts at the left edge like the first:\n{out}"
    );
    assert!(
        out.lines().all(|line| !line.starts_with(' ')),
        "no line of the answer is indented:\n{out}"
    );

    let (ok, out) = run_program(&home.path, &args, None).await;
    assert!(ok, "{out}");
    assert!(out.contains("already installed"), "{out}");
    assert!(!out.contains("Restart Claude Code"), "{out}");
    // A full sentence, and a hint for a session that was open before the first install.
    let line = out.lines().find(|l| l.contains("already installed")).unwrap();
    assert!(line.contains("settings.json. Nothing changed."), "{line}");
    assert!(line.ends_with("picks them up when it is restarted."), "{line}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_taken_port_is_explained_with_the_next_step() {
    let home = ScratchHome::new("port-taken");
    let taken = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = taken.local_addr().unwrap().port().to_string();
    let db = home.path.join("state.db").display().to_string();

    let (ok, out) = run_program(
        &home.path,
        &["local", "--port", port.as_str(), "--db", db.as_str()],
        None,
    )
    .await;
    assert!(!ok, "{out}");
    assert!(
        out.contains(&format!("Something is already listening on 127.0.0.1:{port}")),
        "{out}"
    );
    assert!(out.contains("failuremode status --server"), "{out}");
    assert!(out.contains("`--port`"), "{out}");
    assert!(!out.contains("os error"), "{out}");
}

/// Starts `failuremode server` on any free port with a scratch home and database, reads
/// what it prints and logs until `done` is satisfied, then stops it. Returns everything seen.
async fn what_a_started_hub_says(home: &ScratchHome, db: &str, done: fn(&str) -> bool) -> String {
    use tokio::io::{AsyncBufReadExt, BufReader};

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
    // Port 0 asks for any free port, so this never meets a server that is already running.
    let mut child = command
        .args(["server", "--host", "127.0.0.1", "--port", "0", "--db", db])
        .env("HOME", &home.path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .expect("start failuremode server");

    // What is printed for the person, and the log, as one stream of lines.
    let (lines_in, mut lines_out) = tokio::sync::mpsc::unbounded_channel::<String>();
    let printed = BufReader::new(child.stdout.take().unwrap());
    let logged = BufReader::new(child.stderr.take().unwrap());
    let forward_printed = lines_in.clone();
    tokio::spawn(async move {
        let mut lines = printed.lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let _ = forward_printed.send(line);
        }
    });
    tokio::spawn(async move {
        let mut lines = logged.lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let _ = lines_in.send(line);
        }
    });

    let mut seen = String::new();
    let read = tokio::time::timeout(std::time::Duration::from_secs(30), async {
        while let Some(line) = lines_out.recv().await {
            seen.push_str(&line);
            seen.push('\n');
            if done(&seen) {
                break;
            }
        }
    })
    .await;
    let _ = child.kill().await;
    assert!(read.is_ok(), "the hub said only this in 30 seconds:\n{seen}");
    seen
}

#[tokio::test(flavor = "multi_thread")]
async fn a_started_hub_says_where_it_listens_and_shows_the_key_it_made_exactly_once() {
    let home = ScratchHome::new("hub-start");
    let db = home.path.join("hub.db").display().to_string();

    // The first start makes the admin key and shows it.
    let first = what_a_started_hub_says(&home, &db, |seen| {
        seen.contains("FailureMode server started")
            && seen.contains("Paste it into the dashboard to sign in.")
    })
    .await;
    assert!(first.contains("listen=http://127.0.0.1:"), "the log line is kept:\n{first}");
    assert!(!first.contains('\u{1b}'), "no colour codes when the output is not a terminal:\n{first}");
    assert!(
        first.contains("The FailureMode hub is running. Open http://127.0.0.1:"),
        "a plain line says what to open:\n{first}"
    );
    assert!(
        first.contains("This is your admin key. Copy it now: it is shown only this once"),
        "a hub that makes its own admin key must say to copy it now:\n{first}"
    );
    let key_lines: Vec<&str> = first.lines().filter(|line| line.contains("fm_live_")).collect();
    assert_eq!(key_lines.len(), 1, "the key is shown once, on a line of its own:\n{first}");
    let key = key_lines[0].trim();
    assert!(key.starts_with("fm_live_") && !key.contains(' '), "{key_lines:?}");

    // A later start on the same database shows no key, and says how to get back in.
    let later = what_a_started_hub_says(&home, &db, |seen| {
        seen.contains("FailureMode server started") && seen.contains("Sign in with an API key.")
    })
    .await;
    assert!(!later.contains("fm_live_"), "the key must not be printed again:\n{later}");
    assert!(!later.contains("Copy it now"), "{later}");
    assert!(
        later.contains("The first admin key was shown once, when this server first started."),
        "{later}"
    );
    assert!(later.contains("FAILUREMODE_ADMIN_KEY"), "{later}");
}
