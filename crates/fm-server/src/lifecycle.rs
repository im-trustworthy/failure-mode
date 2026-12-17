//! Seeing what FailureMode is doing on this computer, turning it down, and taking it out:
//! `failuremode status`, `pause`, `resume`, `stop`, `start` and `remove`.
//!
//! Every function here works from a [`Locations`] value and a [`ServiceController`], so a
//! test can run the whole story in a scratch folder with a stand-in service manager. Each
//! command returns a report that says what was found and what was done; `main.rs` prints it.

use std::fs;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{bail, Result};
use chrono::{DateTime, Local, Utc};
use fm_capture::claude_hook::{
    count_failuremode_claude_hooks, disconnect_claude_settings, enabled_failuremode_plugin,
    inspect_claude_hooks, read_hook_status, HookPaths, HookStatus,
};
use serde::Serialize;

use crate::config::FileConfig;
use crate::open::open_hint;
use crate::daemon::{
    default_service_path, install_daemon_with, service_path_under, uninstall_daemon_with,
    DaemonInstallOutcome, DaemonInstallSpec, ServiceController,
};

/// The pause switch: one small file that every part of FailureMode reads. It lives with the
/// capture adapters, so the hook, `wrap`, `proxy` and the companion share one answer to
/// "is it paused?" and one tally of what was not recorded.
pub use fm_capture::pause;

use pause::{PauseReading, PauseState};

/// The folders and files FailureMode uses on one computer, all found from the home folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Locations {
    pub home: PathBuf,
    /// `~/.failuremode`: the database, session buffers, logs and small state files.
    pub data_dir: PathBuf,
    /// `~/.config/failuremode`: `config.toml`.
    pub config_dir: PathBuf,
    /// `~/.claude/settings.json`, where `failuremode connect claude` puts its hooks. When
    /// `CLAUDE_CONFIG_DIR` is set, `settings.json` in that folder, as Claude Code reads it.
    pub claude_settings: PathBuf,
    /// The launchd or systemd file written by `failuremode install`.
    pub service_file: PathBuf,
    /// `macos-launchd` or `linux-systemd`.
    pub service_platform: &'static str,
}

impl Locations {
    pub fn under_home(home: &Path) -> Self {
        let (service_file, service_platform) = service_path_under(home);
        Self {
            home: home.to_path_buf(),
            data_dir: home.join(".failuremode"),
            config_dir: home.join(".config/failuremode"),
            claude_settings: home.join(".claude/settings.json"),
            service_file,
            service_platform,
        }
    }

    /// Finds the folders from `HOME`, and Claude Code's settings file from
    /// `CLAUDE_CONFIG_DIR` when that is set. Fails when `HOME` is missing, because a command
    /// that deletes things must not guess where they are.
    pub fn from_env() -> Result<Self> {
        Self::from_vars(
            &std::env::var("HOME").unwrap_or_default(),
            std::env::var("CLAUDE_CONFIG_DIR").ok().as_deref(),
            std::env::current_dir().ok().as_deref(),
        )
    }

    /// [`Locations::from_env`] with the values given rather than read. `working_dir` is
    /// where a relative `CLAUDE_CONFIG_DIR` starts from.
    pub fn from_vars(
        home: &str,
        claude_config_dir: Option<&str>,
        working_dir: Option<&Path>,
    ) -> Result<Self> {
        let trimmed = home.trim();
        if trimmed.is_empty() || !Path::new(trimmed).is_absolute() {
            bail!("the HOME folder is not set, so FailureMode cannot find its files");
        }
        let trimmed = trimmed.trim_end_matches('/');
        let mut locations = Self::under_home(Path::new(if trimmed.is_empty() {
            "/"
        } else {
            trimmed
        }));
        if let Some(dir) = claude_config_dir.map(str::trim).filter(|dir| !dir.is_empty()) {
            let dir = if dir == "~" {
                locations.home.clone()
            } else if let Some(rest) = dir.strip_prefix("~/") {
                locations.home.join(rest)
            } else {
                PathBuf::from(dir)
            };
            let dir = match working_dir {
                Some(start) if dir.is_relative() => start.join(dir),
                _ => dir,
            };
            locations.claude_settings = dir.join("settings.json");
        }
        Ok(locations)
    }

    pub fn pause_file(&self) -> PathBuf {
        pause::pause_file_in(&self.data_dir)
    }

    pub fn config_file(&self) -> PathBuf {
        self.config_dir.join("config.toml")
    }

    pub fn hook_paths(&self) -> HookPaths {
        HookPaths::under(&self.data_dir)
    }

    /// A path as a person would type it: `~/.failuremode` instead of the full home path.
    pub fn show(&self, path: &Path) -> String {
        match path.strip_prefix(&self.home) {
            Ok(rest) if rest.as_os_str().is_empty() => "~".to_string(),
            Ok(rest) => format!("~/{}", rest.display()),
            Err(_) => path.display().to_string(),
        }
    }
}

// ---------------------------------------------------------------------------------------
// Small helpers for plain-language output
// ---------------------------------------------------------------------------------------

/// Reads a pause length such as `30m`, `2h` or `1d`.
pub fn parse_pause_length(raw: &str) -> Result<chrono::Duration, String> {
    let help = "Use a number and a unit, like 30m, 2h or 1d.";
    let text = raw.trim().to_ascii_lowercase();
    let split = text
        .find(|c: char| !c.is_ascii_digit())
        .ok_or_else(|| format!("'{raw}' has no unit. {help}"))?;
    let (digits, unit) = text.split_at(split);
    let amount: i64 = digits
        .parse()
        .map_err(|_| format!("'{raw}' is not a length of time. {help}"))?;
    let seconds_per_unit = match unit.trim() {
        "s" | "sec" | "secs" | "second" | "seconds" => 1,
        "m" | "min" | "mins" | "minute" | "minutes" => 60,
        "h" | "hr" | "hrs" | "hour" | "hours" => 60 * 60,
        "d" | "day" | "days" => 24 * 60 * 60,
        "w" | "week" | "weeks" => 7 * 24 * 60 * 60,
        _ => return Err(format!("'{raw}' is not a length of time. {help}")),
    };
    let seconds = amount
        .checked_mul(seconds_per_unit)
        .filter(|total| *total > 0 && *total <= 366 * 24 * 60 * 60)
        .ok_or_else(|| format!("'{raw}' must be more than zero and at most a year. {help}"))?;
    Ok(chrono::Duration::seconds(seconds))
}

fn plural(count: i64, word: &str) -> String {
    if count == 1 {
        format!("1 {word}")
    } else {
        format!("{count} {word}s")
    }
}

/// A length of time in words: `30 minutes`, `2 hours`, `1 day`.
pub fn human_span(span: chrono::Duration) -> String {
    let seconds = span.num_seconds().max(0);
    if seconds < 60 {
        return "less than a minute".to_string();
    }
    let minutes = (seconds + 30) / 60;
    if minutes >= 24 * 60 && minutes % (24 * 60) == 0 {
        plural(minutes / (24 * 60), "day")
    } else if minutes < 60 {
        plural(minutes, "minute")
    } else if minutes < 48 * 60 {
        let (hours, rest) = (minutes / 60, minutes % 60);
        if rest == 0 {
            plural(hours, "hour")
        } else {
            format!("{} {}", plural(hours, "hour"), plural(rest, "minute"))
        }
    } else {
        plural((minutes + 12 * 60) / (24 * 60), "day")
    }
}

/// A size in words: `0 bytes`, `340 KB`, `1.2 MB`.
pub fn human_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    let b = bytes as f64;
    if bytes < 1024 {
        plural(bytes as i64, "byte")
    } else if b < KB * KB {
        format!("{:.0} KB", b / KB)
    } else if b < KB * KB * KB {
        format!("{:.1} MB", b / (KB * KB))
    } else {
        format!("{:.1} GB", b / (KB * KB * KB))
    }
}

/// A moment on this computer's clock: `2026-03-01 15:04`.
pub fn local_time(at: DateTime<Utc>) -> String {
    at.with_timezone(&Local).format("%Y-%m-%d %H:%M").to_string()
}

/// Total size of everything in a folder. Links are counted, not followed.
pub fn dir_size(path: &Path) -> u64 {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return 0;
    };
    if !meta.is_dir() {
        return meta.len();
    }
    fs::read_dir(path)
        .map(|entries| {
            entries
                .filter_map(|entry| entry.ok())
                .map(|entry| dir_size(&entry.path()))
                .sum()
        })
        .unwrap_or(0)
}

/// A path for a command the person will paste: `~/...` when that is safe, quoted otherwise.
fn path_for_command(locations: &Locations, path: &Path) -> String {
    let short = locations.show(path);
    if shell_quote(&short) == short {
        short
    } else {
        shell_quote(&path.display().to_string())
    }
}

/// Quotes a path for pasting into a shell, only when it needs it.
fn shell_quote(text: &str) -> String {
    let plain = !text.is_empty()
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "/._-+:@%~".contains(c));
    if plain {
        text.to_string()
    } else {
        format!("'{}'", text.replace('\'', "'\\''"))
    }
}

/// Shows where a server is without anything that might be a secret: the scheme, host and
/// port of the address, never a user name, password, path or query.
fn address_without_secrets(raw: &str) -> String {
    match reqwest::Url::parse(raw.trim()) {
        Ok(url) => match (url.host_str(), url.port()) {
            (Some(host), Some(port)) => format!("{}://{host}:{port}", url.scheme()),
            (Some(host), None) => format!("{}://{host}", url.scheme()),
            _ => "an address that could not be read".to_string(),
        },
        Err(_) => "an address that could not be read".to_string(),
    }
}

// ---------------------------------------------------------------------------------------
// Does the hub take this computer's sync key?
// ---------------------------------------------------------------------------------------

/// What a hub said about the sync key this computer sends it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum HubKeyCheck {
    /// The hub knows the key and it may send runs (or the hub asks for no key).
    Accepted,
    /// The hub asks for a key and none is set on this computer.
    NoKey,
    /// The hub turned the key down: it is wrong, revoked, or for another hub.
    Rejected { http_status: u16 },
    /// The hub knows the key, but the key may not send runs.
    NoSyncPermission,
    /// The hub could not be asked, or gave an answer this version cannot read.
    Unknown { why: String },
}

impl HubKeyCheck {
    /// True when runs from this computer will not get into the hub because of the key.
    pub fn blocks_sync(&self) -> bool {
        matches!(self, Self::NoKey | Self::Rejected { .. } | Self::NoSyncPermission)
    }

    /// One sentence, without a full stop, saying what is wrong and what to do. `None` when
    /// the key is fine or the hub could not be asked.
    pub fn problem(&self) -> Option<String> {
        match self {
            Self::NoKey => Some(
                "The hub asks for a sync key and this computer has none, so its runs will not reach the hub. Ask the hub's admin for a sync key and set it as `enroll_token` in config.toml".to_string(),
            ),
            Self::Rejected { http_status } => Some(format!(
                "The hub turned down this computer's sync key (HTTP {http_status}), so its runs will not reach the hub. The key is wrong, revoked or for another hub: ask the hub's admin for a new sync key and set it as `enroll_token` in config.toml"
            )),
            Self::NoSyncPermission => Some(
                "The hub knows this computer's key, but the key may not send runs, so they will not reach the hub. Ask the hub's admin for a key with the sync scope".to_string(),
            ),
            Self::Accepted | Self::Unknown { .. } => None,
        }
    }
}

/// Asks the hub at `hub_url` whether it takes `key` for sync (`GET /v1/session`). Reads only;
/// waits at most a few seconds. The key is sent to that hub alone and never printed.
pub async fn check_hub_key(hub_url: &str, key: Option<&str>) -> HubKeyCheck {
    let key = key.map(str::trim).filter(|k| !k.is_empty());
    let Ok(client) = reqwest::Client::builder()
        .timeout(Duration::from_secs(3))
        .connect_timeout(Duration::from_secs(2))
        .build()
    else {
        return HubKeyCheck::Unknown { why: "no HTTP client".to_string() };
    };
    let url = format!("{}/v1/session", hub_url.trim().trim_end_matches('/'));
    let mut request = client.get(&url);
    if let Some(key) = key {
        request = request.bearer_auth(key);
    }
    let response = match request.send().await {
        Ok(response) => response,
        Err(err) => {
            let why = if err.is_timeout() {
                "the hub did not answer in time"
            } else if err.is_connect() {
                "could not connect to the hub"
            } else {
                "the request to the hub could not be sent"
            };
            return HubKeyCheck::Unknown { why: why.to_string() };
        }
    };
    let status = response.status().as_u16();
    if status == 401 || status == 403 {
        return match key {
            Some(_) => HubKeyCheck::Rejected { http_status: status },
            None => HubKeyCheck::NoKey,
        };
    }
    if !response.status().is_success() {
        return HubKeyCheck::Unknown { why: format!("the hub answered HTTP {status}") };
    }
    let Ok(body) = response.json::<serde_json::Value>().await else {
        return HubKeyCheck::Unknown { why: "the hub's answer could not be read".to_string() };
    };
    let flag = |pointer: &str| body.pointer(pointer).and_then(serde_json::Value::as_bool);
    match (flag("/auth_required"), flag("/authenticated"), flag("/access/sync")) {
        (Some(false), _, _) => HubKeyCheck::Accepted,
        (Some(true), Some(true), Some(true)) => HubKeyCheck::Accepted,
        (Some(true), Some(true), Some(false)) => HubKeyCheck::NoSyncPermission,
        (Some(true), Some(false), _) if key.is_none() => HubKeyCheck::NoKey,
        (Some(true), Some(false), _) => HubKeyCheck::Rejected { http_status: 401 },
        _ => HubKeyCheck::Unknown { why: "the hub's answer could not be read".to_string() },
    }
}

// ---------------------------------------------------------------------------------------
// Is the companion answering?
// ---------------------------------------------------------------------------------------

/// What came back from `GET <server>/healthz`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CompanionProbe {
    pub url: String,
    /// True when anything at all answered at the address.
    pub answers: bool,
    /// True when the answer is a FailureMode health report.
    pub running: bool,
    pub version: Option<String>,
    pub mode: Option<String>,
    /// What the running companion says about the pause switch. `None` when nothing is
    /// running, or when it is an older version that does not say.
    pub capture_paused: Option<bool>,
    /// Whether the running companion sends its runs to a hub. `None` when nothing is running.
    pub sync_enabled: Option<bool>,
    /// What the running companion says it is failing to do right now, such as an alert
    /// that does not get through or runs that do not reach the hub.
    pub problems: Vec<CompanionProblem>,
    /// The process id the companion reports. `None` from versions that do not say.
    #[serde(skip)]
    pub pid: Option<u32>,
}

/// One thing the running companion reports it cannot do, in its own words.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CompanionProblem {
    pub message: String,
    /// Short detail such as `HTTP 404`, or what the hub said about the sync key. May be empty.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub detail: String,
    pub next_step: String,
}

/// The port in `server_url` when it is not the default address, so a command that starts
/// FailureMode starts it where it was looked for. `None` for `http://127.0.0.1:4318`.
fn port_other_than_default(server_url: &str) -> Option<String> {
    let rest = server_url.trim().trim_end_matches('/');
    let rest = rest.split_once("://").map_or(rest, |(_, rest)| rest);
    let authority = rest.split('/').next().unwrap_or(rest);
    let (host, port) = match authority.rsplit_once(':') {
        Some((host, port)) if !port.is_empty() && port.chars().all(|c| c.is_ascii_digit()) => {
            (host, port.to_string())
        }
        _ => (authority, "80".to_string()),
    };
    // A companion runs on this computer. For any other host no port is guessed.
    let loopback = matches!(host, "127.0.0.1" | "localhost" | "[::1]");
    (loopback && port != "4318").then_some(port)
}

/// The command that runs FailureMode in a terminal at `server_url`: `failuremode local` on
/// the default address, `failuremode local --port <n>` on another.
pub fn local_command_for(server_url: &str) -> String {
    match port_other_than_default(server_url) {
        Some(port) => format!("failuremode local --port {port}"),
        None => "failuremode local".to_string(),
    }
}

/// The command that installs the background service at `server_url`, in the same way.
pub fn install_command_for(server_url: &str) -> String {
    match port_other_than_default(server_url) {
        Some(port) => format!("failuremode install --port {port}"),
        None => "failuremode install".to_string(),
    }
}

/// Asks the companion whether it is there. Waits at most a second and a half.
pub async fn probe_companion(server_url: &str) -> CompanionProbe {
    let url = server_url.trim().trim_end_matches('/').to_string();
    let mut probe = CompanionProbe {
        url: url.clone(),
        answers: false,
        running: false,
        version: None,
        mode: None,
        capture_paused: None,
        sync_enabled: None,
        problems: Vec::new(),
        pid: None,
    };
    let Ok(client) = reqwest::Client::builder()
        .timeout(Duration::from_millis(1500))
        .connect_timeout(Duration::from_millis(1000))
        .build()
    else {
        return probe;
    };
    let Ok(response) = client.get(format!("{url}/healthz")).send().await else {
        return probe;
    };
    probe.answers = true;
    if !response.status().is_success() {
        return probe;
    }
    if let Ok(body) = response.json::<serde_json::Value>().await {
        let text = |key: &str| body.get(key).and_then(|v| v.as_str()).map(str::to_string);
        if text("status").as_deref() == Some("ok") {
            probe.version = text("version");
            probe.mode = text("mode");
            probe.running = probe.version.is_some();
            probe.capture_paused = body.get("capture_paused").and_then(|v| v.as_bool());
            probe.sync_enabled = body.get("sync_enabled").and_then(|v| v.as_bool());
            probe.problems = companion_problems(&body);
            probe.pid = body
                .get("pid")
                .and_then(|v| v.as_u64())
                .and_then(|v| u32::try_from(v).ok());
        }
    }
    probe
}

/// The `system_problems` list of a health report, as sentences for the person.
pub fn companion_problems(health: &serde_json::Value) -> Vec<CompanionProblem> {
    let text = |problem: &serde_json::Value, key: &str| {
        problem
            .get(key)
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .trim()
            .to_string()
    };
    health
        .get("system_problems")
        .and_then(|v| v.as_array())
        .map(|problems| {
            problems
                .iter()
                .map(|problem| CompanionProblem {
                    message: text(problem, "message"),
                    detail: text(problem, "detail"),
                    next_step: text(problem, "next_step"),
                })
                .filter(|problem| !problem.message.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------------------
// failuremode status
// ---------------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CaptureState {
    pub paused: bool,
    pub paused_at: Option<DateTime<Utc>>,
    pub until: Option<DateTime<Utc>>,
    pub reason: Option<String>,
    pub pause_file: PathBuf,
    /// Runs that arrived during this pause and were not recorded.
    pub not_recorded: u64,
    /// Set when the pause file exists but cannot be read.
    pub problem: Option<String>,
    /// Set when the running companion does not agree with the pause file.
    pub companion_disagrees: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ServiceState {
    pub installed: bool,
    /// `None` when not installed, or when the operating system could not be asked.
    pub loaded: Option<bool>,
    pub service_file: PathBuf,
    pub platform: &'static str,
    pub problem: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ClaudeCodeState {
    /// True when Claude Code sends its runs to FailureMode: by the plugin, or by hooks that
    /// are all there, each running a program that exists, with hooks not switched off.
    pub connected: bool,
    /// FailureMode hooks written into the settings file by `failuremode connect claude`,
    /// whether or not they would run.
    pub hooks: usize,
    /// Why the hooks in the file would not record a run, when there are some and they
    /// would not.
    pub hooks_will_not_run: Option<String>,
    /// The FailureMode plugin for Claude Code, when the settings file turns it on
    /// (`failuremode@failuremode`).
    pub plugin: Option<String>,
    /// True when both are active, which records every run twice.
    pub connected_twice: bool,
    pub settings_file: PathBuf,
    pub settings_file_found: bool,
    pub problem: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HubState {
    pub configured: bool,
    /// Scheme, host and port only.
    pub address: Option<String>,
    /// `config.toml` or `FM_HUB_URL`.
    pub set_in: Option<String>,
    pub config_file: PathBuf,
    pub config_file_found: bool,
    pub problem: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DataState {
    pub folder: PathBuf,
    pub found: bool,
    pub size_bytes: u64,
    /// Set when `config.toml` keeps the database outside the data folder.
    pub database_elsewhere: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HookDeliveryState {
    #[serde(flatten)]
    pub record: HookStatus,
    pub undelivered_folder: PathBuf,
    pub status_file: PathBuf,
    pub problem: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NextStep {
    pub command: String,
    pub why: String,
}

/// Everything `failuremode status` reports.
#[derive(Debug, Clone, Serialize)]
pub struct StatusReport {
    pub cli_version: String,
    pub companion: CompanionProbe,
    pub capture: CaptureState,
    pub service: ServiceState,
    pub claude_code: ClaudeCodeState,
    pub hub: HubState,
    pub data: DataState,
    pub hook_delivery: HookDeliveryState,
    pub next_steps: Vec<NextStep>,
}

/// What `gather_status` needs to know from the outside.
pub struct StatusInputs<'a> {
    pub locations: &'a Locations,
    pub controller: &'a dyn ServiceController,
    pub server_url: &'a str,
    /// The path of the running program, used to recognise the hooks it installed.
    pub binary_path: &'a str,
    /// The value of `FM_HUB_URL`, when set.
    pub hub_url_from_env: Option<String>,
    pub now: DateTime<Utc>,
}

fn capture_state(pause_file: &Path, now: DateTime<Utc>) -> CaptureState {
    let mut state = CaptureState {
        paused: false,
        paused_at: None,
        until: None,
        reason: None,
        pause_file: pause_file.to_path_buf(),
        not_recorded: 0,
        problem: None,
        companion_disagrees: None,
    };
    match pause::read_pause(pause_file, now) {
        PauseReading::NotPaused => {}
        PauseReading::Paused(pause) => {
            state.paused = true;
            state.paused_at = Some(pause.paused_at);
            state.until = pause.until;
            state.reason = pause.reason;
        }
        PauseReading::Unreadable(why) => {
            state.paused = true;
            state.problem = Some(why);
        }
    }
    if state.paused {
        state.not_recorded = pause::not_recorded_count(pause_file);
    }
    state
}

/// Compares the pause file with what the running companion says. They are one switch, so a
/// difference means the companion is not reading this file: it is an older version, or it
/// runs with a different home folder. Returns a sentence for the person, or `None` when the
/// two agree or there is nothing to compare.
pub fn pause_disagreement(file_says_paused: bool, companion: &CompanionProbe) -> Option<String> {
    // A hub has no pause switch, so there is nothing to compare.
    if !companion.running || companion.mode.as_deref() != Some("local") {
        return None;
    }
    match (file_says_paused, companion.capture_paused) {
        (true, Some(false)) => Some(format!(
            "the companion at {} is still recording, because it does not read this pause file. Restart it with this version of FailureMode",
            companion.url
        )),
        (true, None) => Some(format!(
            "the companion at {} is an older version that keeps recording what is sent to it. Restart it with this version of FailureMode",
            companion.url
        )),
        (false, Some(true)) => Some(format!(
            "the companion at {} says capture is paused, so it reads a pause file in a different home folder",
            companion.url
        )),
        _ => None,
    }
}

/// `3 runs were not recorded` for the status and doctor lines.
pub fn not_recorded_so_far(count: u64) -> String {
    match count {
        0 => "No runs have arrived since".to_string(),
        1 => "1 run arrived and was not recorded".to_string(),
        n => format!("{n} runs arrived and were not recorded"),
    }
}

fn service_state(locations: &Locations, controller: &dyn ServiceController) -> ServiceState {
    let installed = locations.service_file.exists();
    // The operating system is asked only about a service this home folder has installed.
    let (loaded, problem) = if installed {
        match controller.is_loaded() {
            Ok(loaded) => (Some(loaded), None),
            Err(err) => (None, Some(err)),
        }
    } else {
        (None, None)
    };
    ServiceState {
        installed,
        loaded,
        service_file: locations.service_file.clone(),
        platform: locations.service_platform,
        problem,
    }
}

fn claude_code_state(settings_file: &Path, binary_path: &str) -> ClaudeCodeState {
    let (hooks, will_not_run, plugin, problem) = match (
        inspect_claude_hooks(settings_file, binary_path, None),
        enabled_failuremode_plugin(settings_file),
    ) {
        (Ok(report), Ok(plugin)) => (report.failuremode_hooks(), report.why_not(), plugin, None),
        (Err(err), _) | (_, Err(err)) => (0, None, None, Some(format!("{err:#}"))),
    };
    let hooks_work = hooks > 0 && will_not_run.is_none();
    ClaudeCodeState {
        connected: hooks_work || plugin.is_some(),
        hooks,
        hooks_will_not_run: will_not_run,
        connected_twice: hooks_work && plugin.is_some(),
        plugin,
        settings_file: settings_file.to_path_buf(),
        settings_file_found: settings_file.exists(),
        problem,
    }
}

pub(crate) fn read_config_file(config_file: &Path) -> Result<Option<FileConfig>, String> {
    let raw = match fs::read_to_string(config_file) {
        Ok(raw) => raw,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(format!("it could not be read ({err})")),
    };
    toml::from_str::<FileConfig>(&raw)
        .map(Some)
        .map_err(|err| format!("it is not valid TOML ({})", err.message()))
}

fn hub_state(config_file: &Path, hub_url_from_env: Option<&str>) -> (HubState, Option<FileConfig>) {
    let (config, problem) = match read_config_file(config_file) {
        Ok(config) => (config, None),
        Err(why) => (None, Some(why)),
    };
    let from_env = hub_url_from_env.map(str::trim).filter(|url| !url.is_empty());
    let from_file = config
        .as_ref()
        .and_then(|c| c.hub_url.as_deref())
        .map(str::trim)
        .filter(|url| !url.is_empty());
    let (address, set_in) = match (from_env, from_file) {
        (Some(url), _) => (Some(address_without_secrets(url)), Some("FM_HUB_URL")),
        (None, Some(url)) => (Some(address_without_secrets(url)), Some("config.toml")),
        (None, None) => (None, None),
    };
    let state = HubState {
        configured: address.is_some(),
        address,
        set_in: set_in.map(str::to_string),
        config_file: config_file.to_path_buf(),
        config_file_found: config_file.exists(),
        problem,
    };
    (state, config)
}

/// The database path from `config.toml`, when it points outside the data folder.
fn database_outside_data_dir(locations: &Locations, config: Option<&FileConfig>) -> Option<PathBuf> {
    let raw = config?.db_path.as_deref()?.trim();
    if raw.is_empty() {
        return None;
    }
    let path = match raw.strip_prefix("~/") {
        Some(rest) => locations.home.join(rest),
        None => PathBuf::from(raw),
    };
    (!path.starts_with(&locations.data_dir)).then_some(path)
}

fn hook_delivery_state(paths: &HookPaths) -> HookDeliveryState {
    let (record, problem) = match read_hook_status(&paths.status_file) {
        Ok(record) => (record.unwrap_or_default(), None),
        Err(err) => (HookStatus::default(), Some(format!("{err:#}"))),
    };
    HookDeliveryState {
        record,
        undelivered_folder: paths.undelivered_dir.clone(),
        status_file: paths.status_file.clone(),
        problem,
    }
}

fn next_steps(report: &StatusReport) -> Vec<NextStep> {
    let step = |command: &str, why: &str| NextStep {
        command: command.to_string(),
        why: why.to_string(),
    };
    let mut steps = Vec::new();

    if !report.companion.running {
        if report.service.installed {
            steps.push(step("failuremode start", "start the background service"));
        } else {
            let address = &report.companion.url;
            steps.push(step(&local_command_for(address), "run FailureMode in this terminal"));
            steps.push(step(
                &install_command_for(address),
                "keep it running in the background",
            ));
        }
    }
    if report.capture.paused {
        steps.push(step("failuremode resume", "start recording again"));
    }
    if report.claude_code.connected_twice {
        steps.push(step(
            "failuremode disconnect claude",
            "stop recording every Claude Code run twice (the plugin stays)",
        ));
    } else if report.claude_code.hooks_will_not_run.is_some() && report.claude_code.plugin.is_some() {
        steps.push(step(
            "failuremode disconnect claude",
            "take out the leftover Claude Code hooks (the plugin stays)",
        ));
    } else if report.claude_code.hooks_will_not_run.is_some() {
        steps.push(step(
            "failuremode connect claude",
            "repair the Claude Code hooks",
        ));
    } else if !report.claude_code.connected && report.claude_code.problem.is_none() {
        steps.push(step(
            "failuremode connect claude",
            "let FailureMode watch Claude Code (or use the plugin, never both)",
        ));
    }
    if report.hook_delivery.record.undelivered_count > 0
        || report.hook_delivery.problem.is_some()
        || !report.companion.problems.is_empty()
    {
        steps.push(step("failuremode doctor", "find out what is wrong"));
    }
    if steps.is_empty() {
        steps.push(step(
            "failuremode pause --for 1h",
            "stop recording for a while",
        ));
        steps.push(step(
            "failuremode doctor",
            "check every part more closely",
        ));
    }
    steps.truncate(2);
    steps
}

/// Looks at every part of FailureMode on this computer. Changes nothing.
pub async fn gather_status(inputs: StatusInputs<'_>) -> StatusReport {
    let locations = inputs.locations;
    let (hub, config) = hub_state(&locations.config_file(), inputs.hub_url_from_env.as_deref());
    let data_found = locations.data_dir.exists();

    let companion = probe_companion(inputs.server_url).await;
    let mut capture = capture_state(&locations.pause_file(), inputs.now);
    capture.companion_disagrees = pause_disagreement(capture.paused, &companion);

    let mut report = StatusReport {
        cli_version: env!("CARGO_PKG_VERSION").to_string(),
        companion,
        capture,
        service: service_state(locations, inputs.controller),
        claude_code: claude_code_state(&locations.claude_settings, inputs.binary_path),
        hub,
        data: DataState {
            folder: locations.data_dir.clone(),
            found: data_found,
            size_bytes: dir_size(&locations.data_dir),
            database_elsewhere: database_outside_data_dir(locations, config.as_ref()),
        },
        hook_delivery: hook_delivery_state(&locations.hook_paths()),
        next_steps: Vec::new(),
    };
    report.next_steps = next_steps(&report);
    report
}

/// One short screen a person can read.
pub fn render_status(report: &StatusReport, locations: &Locations, now: DateTime<Utc>) -> String {
    let mut lines: Vec<(&str, String)> = Vec::new();

    let companion = &report.companion;
    lines.push((
        "Companion",
        if companion.running {
            let version = companion.version.as_deref().unwrap_or("unknown");
            if version == report.cli_version {
                format!("running at {} (version {version})", companion.url)
            } else {
                format!(
                    "running at {} (version {version}; this command is version {})",
                    companion.url, report.cli_version
                )
            }
        } else if companion.answers {
            format!(
                "not running (something answers at {}, but it is not FailureMode)",
                companion.url
            )
        } else {
            format!("not running (nothing answers at {})", companion.url)
        },
    ));

    // What the companion itself is failing to do belongs on this screen, so that "running"
    // is never read as "all is well".
    for (index, problem) in companion.problems.iter().enumerate() {
        let mut text = problem.message.trim_end_matches('.').to_string();
        if !problem.detail.is_empty() {
            text.push_str(&format!(": {}", problem.detail.trim_end_matches('.')));
        }
        if !problem.next_step.is_empty() {
            text.push_str(&format!(". {}", problem.next_step.trim_end_matches('.')));
        }
        lines.push((if index == 0 { "Problem" } else { "" }, text));
    }

    let capture = &report.capture;
    lines.push((
        "Capture",
        if let Some(problem) = &capture.problem {
            format!(
                "paused, to be safe: the pause file cannot be read ({problem}). Run `failuremode resume` to turn capture back on"
            )
        } else if capture.paused {
            let mut text = match capture.until {
                Some(until) => format!(
                    "paused until {} ({} left)",
                    local_time(until),
                    human_span(until - now)
                ),
                None => "paused until you run `failuremode resume`".to_string(),
            };
            if let Some(reason) = capture.reason.as_deref().filter(|r| !r.trim().is_empty()) {
                text.push_str(&format!(". Reason: {reason}"));
            }
            text.push_str(&format!(". {}", not_recorded_so_far(capture.not_recorded)));
            text
        } else {
            "on".to_string()
        },
    ));
    if let Some(disagreement) = &capture.companion_disagrees {
        lines.push(("", format!("Warning: {disagreement}.")));
    }

    let service = &report.service;
    lines.push((
        "Service",
        match (service.installed, service.loaded) {
            (false, _) => "not installed".to_string(),
            (true, Some(true)) => "installed and running".to_string(),
            (true, Some(false)) => "installed but stopped".to_string(),
            (true, None) => format!(
                "installed, but the operating system could not say whether it is running ({})",
                service.problem.as_deref().unwrap_or("no reason given")
            ),
        },
    ));

    let claude = &report.claude_code;
    let settings = locations.show(&claude.settings_file);
    lines.push((
        "Claude Code",
        if let Some(problem) = &claude.problem {
            format!("unknown: {problem}")
        } else if claude.connected_twice {
            format!(
                "connected twice, so every run is recorded twice ({} in {settings} and the FailureMode plugin). Run `failuremode disconnect claude` to keep only the plugin",
                plural(claude.hooks as i64, "hook")
            )
        } else if let (Some(why), true) = (&claude.hooks_will_not_run, claude.plugin.is_some()) {
            format!("connected (the FailureMode plugin for Claude Code is turned on in {settings}). FailureMode's hooks are also in that file but {why}")
        } else if let Some(why) = &claude.hooks_will_not_run {
            format!("not connected: FailureMode's hooks are in {settings} but {why}")
        } else if claude.hooks > 0 {
            format!("connected ({} in {settings})", plural(claude.hooks as i64, "hook"))
        } else if claude.plugin.is_some() {
            format!("connected (the FailureMode plugin for Claude Code is turned on in {settings})")
        } else if claude.settings_file_found {
            format!("not connected (no FailureMode hooks or plugin in {settings})")
        } else {
            format!("not connected ({settings} does not exist)")
        },
    ));

    let hub = &report.hub;
    let config_file = locations.show(&hub.config_file);
    lines.push((
        "Team hub",
        if let Some(problem) = &hub.problem {
            format!("unknown: {config_file} was skipped because {problem}")
        } else {
            match (&hub.address, hub.set_in.as_deref()) {
                (Some(address), Some("config.toml")) => format!("{address} (set in {config_file})"),
                (Some(address), Some(source)) => format!("{address} (set by {source})"),
                // A companion started with `--sync-to` sends runs to a hub that no file names.
                _ if companion.sync_enabled == Some(true) => format!(
                    "the companion at {} sends its runs to a hub (set when it was started, not in {config_file})",
                    companion.url
                ),
                _ => "not set up".to_string(),
            }
        },
    ));

    let data = &report.data;
    let folder = locations.show(&data.folder);
    lines.push((
        "Data",
        if data.found {
            format!("{folder} ({})", human_size(data.size_bytes))
        } else {
            format!("{folder} (nothing there yet)")
        },
    ));
    if let Some(database) = &data.database_elsewhere {
        lines.push((
            "Database",
            format!(
                "{} ({}), as set in {config_file}",
                locations.show(database),
                human_size(dir_size(database))
            ),
        ));
    }

    let delivery = &report.hook_delivery;
    let record = &delivery.record;
    lines.push((
        "Undelivered",
        if let Some(problem) = &delivery.problem {
            format!("unknown: {problem}")
        } else if record.undelivered_count > 0 {
            let mut text = format!(
                "{} waiting",
                plural(record.undelivered_count as i64, "run")
            );
            if let Some(since) = record.first_undelivered_at {
                text.push_str(&format!(" since {}", local_time(since)));
            }
            if let Some(error) = &record.last_error {
                text.push_str(&format!(". Last error: {error}"));
            }
            text.push_str(&format!(
                ". {} kept in {} and recorded when the companion starts, or sent again when the next run gets through",
                if record.undelivered_count == 1 { "It is" } else { "They are" },
                locations.show(&delivery.undelivered_folder)
            ));
            text
        } else {
            match record.last_delivered_at {
                Some(at) => format!("none (last run delivered {})", local_time(at)),
                None => "none".to_string(),
            }
        },
    ));

    let recently = now - chrono::Duration::days(7);
    if let Some(dropped_at) = record.last_dropped_at.filter(|at| *at >= recently) {
        if record.dropped_count > 0 {
            lines.push((
                "Given up on",
                format!(
                    "{} in all, most recently {}: {}",
                    plural(record.dropped_count as i64, "run"),
                    local_time(dropped_at),
                    record
                        .last_dropped_reason
                        .as_deref()
                        .unwrap_or("no reason was recorded")
                ),
            ));
        }
    }

    let mut out = String::from("FailureMode status\n\n");
    for (label, text) in &lines {
        out.push_str(&format!("  {label:<13} {text}\n"));
    }
    out.push_str("\nNext:\n");
    let width = report
        .next_steps
        .iter()
        .map(|s| s.command.len())
        .max()
        .unwrap_or(0);
    for step in &report.next_steps {
        out.push_str(&format!(
            "  {:<width$}   {}\n",
            step.command,
            step.why,
            width = width
        ));
    }
    // The last line says how to see it, whenever there is something to see.
    if report.companion.running {
        out.push_str(&format!("\n{}\n", open_hint(&report.companion.url)));
    }
    out
}

// ---------------------------------------------------------------------------------------
// failuremode pause / resume
// ---------------------------------------------------------------------------------------

/// What `failuremode pause` did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PauseOutcome {
    pub paused: bool,
    /// False when capture was already paused in exactly this way.
    pub changed: bool,
    pub was_already_paused: bool,
    pub paused_at: DateTime<Utc>,
    pub until: Option<DateTime<Utc>>,
    pub reason: Option<String>,
    pub pause_file: PathBuf,
    pub message: String,
}

fn until_in_words(until: Option<DateTime<Utc>>, now: DateTime<Utc>) -> String {
    match until {
        Some(until) => format!(
            "until {} ({} from now)",
            local_time(until),
            human_span(until - now)
        ),
        None => "until you turn it back on".to_string(),
    }
}

/// Pauses capture, for a length of time or until `resume`. Pausing a system that is
/// already paused succeeds and says so; a new end time replaces the old one.
pub fn pause_capture(
    pause_file: &Path,
    length: Option<chrono::Duration>,
    reason: Option<String>,
    now: DateTime<Utc>,
) -> Result<PauseOutcome> {
    let now = chrono::SubsecRound::trunc_subsecs(now, 0);
    let until = length.map(|length| now + length);
    let reason = reason
        .map(|r| r.trim().to_string())
        .filter(|r| !r.is_empty());
    let existing = match pause::read_pause(pause_file, now) {
        PauseReading::Paused(state) => Some(state),
        PauseReading::NotPaused | PauseReading::Unreadable(_) => None,
    };
    let was_already_paused = existing.is_some();

    const HOW_TO_RESUME: &str = "To start recording again: failuremode resume";
    let (state, changed, message) = match existing {
        Some(current) if current.until == until && (reason.is_none() || reason == current.reason) => {
            let message = format!(
                "Capture is already paused {}. Nothing changed.\n{HOW_TO_RESUME}",
                until_in_words(current.until, now)
            );
            (current, false, message)
        }
        Some(current) => {
            let state = PauseState {
                paused_at: current.paused_at,
                until,
                reason: reason.or(current.reason),
            };
            let message = format!(
                "Capture was already paused. It is now paused {}.\n{HOW_TO_RESUME}",
                until_in_words(until, now)
            );
            (state, true, message)
        }
        None => {
            let state = PauseState {
                paused_at: now,
                until,
                reason,
            };
            let message = format!(
                "Capture is paused {}.\n\
                 Nothing new is recorded while it is paused. Nothing was deleted, and the dashboard and everything else keep running.\n\
                 {HOW_TO_RESUME}",
                until_in_words(until, now)
            );
            (state, true, message)
        }
    };

    if changed {
        if !was_already_paused {
            // A new pause counts what it turns away from zero.
            pause::clear_not_recorded(pause_file);
        }
        pause::write_pause(pause_file, &state)?;
    }
    Ok(PauseOutcome {
        paused: true,
        changed,
        was_already_paused,
        paused_at: state.paused_at,
        until: state.until,
        reason: state.reason,
        pause_file: pause_file.to_path_buf(),
        message,
    })
}

/// What `failuremode resume` did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ResumeOutcome {
    pub paused: bool,
    pub was_paused: bool,
    /// When the pause that just ended began. `None` when capture was not paused.
    pub paused_at: Option<DateTime<Utc>>,
    /// How many runs arrived during the pause that just ended and were not recorded.
    pub not_recorded: u64,
    pub pause_file: PathBuf,
    pub message: String,
}

/// `3 runs arrived while it was paused and were not recorded.`
fn not_recorded_in_words(count: u64) -> String {
    match count {
        0 => "No runs arrived while it was paused.".to_string(),
        1 => "1 run arrived while it was paused and was not recorded.".to_string(),
        n => format!("{n} runs arrived while it was paused and were not recorded."),
    }
}

/// Turns capture back on. Resuming a system that is not paused succeeds and says so.
pub fn resume_capture(pause_file: &Path, now: DateTime<Utc>) -> Result<ResumeOutcome> {
    let reading = pause::read_pause(pause_file, now);
    let not_recorded = if reading.is_paused() {
        pause::not_recorded_count(pause_file)
    } else {
        0
    };
    // An expired or unreadable file is cleared too, so it cannot confuse anyone later.
    pause::clear_pause(pause_file)?;
    pause::clear_not_recorded(pause_file);
    let (was_paused, paused_at, message) = match reading {
        PauseReading::Paused(state) => (
            true,
            Some(state.paused_at),
            format!(
                "Capture is on again. FailureMode records new agent runs from now.\n\
                 It had been paused since {}. {}",
                local_time(state.paused_at),
                not_recorded_in_words(not_recorded)
            ),
        ),
        PauseReading::Unreadable(_) => (
            true,
            None,
            format!(
                "Capture is on again. The pause file could not be read, so it was removed. {}",
                not_recorded_in_words(not_recorded)
            ),
        ),
        PauseReading::NotPaused => (
            false,
            None,
            "Capture is already on. Nothing changed.".to_string(),
        ),
    };
    Ok(ResumeOutcome {
        paused: false,
        was_paused,
        paused_at,
        not_recorded,
        pause_file: pause_file.to_path_buf(),
        message,
    })
}

// ---------------------------------------------------------------------------------------
// failuremode stop / start
// ---------------------------------------------------------------------------------------

/// How long `stop` and `start` wait for the service to settle before reporting.
#[derive(Debug, Clone, Copy)]
pub struct WaitPolicy {
    pub attempts: u32,
    pub delay: Duration,
}

impl Default for WaitPolicy {
    fn default() -> Self {
        Self {
            attempts: 32,
            delay: Duration::from_millis(250),
        }
    }
}

/// What `failuremode stop` or `failuremode start` did, and what is true afterwards.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ServiceActionReport {
    /// `stop` or `start`.
    pub action: &'static str,
    /// False when the command could not do what was asked.
    pub ok: bool,
    pub service_installed: bool,
    /// What the operating system says after the command. `None` when it could not be asked.
    pub service_loaded: Option<bool>,
    /// Whether anything answers at the companion's address after the command.
    pub companion_answers: bool,
    pub service_file: PathBuf,
    pub server: String,
    /// What the service manager said, when it refused.
    pub error: Option<String>,
    pub message: String,
}

const HAND_STARTED: &str =
    "A companion started by hand in a terminal is stopped with Ctrl-C in that terminal.";

fn log_hint(locations: &Locations) -> String {
    if locations.service_platform == "macos-launchd" {
        format!(
            "The reason is usually in the log: {}",
            locations.show(&locations.data_dir.join("logs/failuremode.stderr.log"))
        )
    } else {
        "The reason is usually in the log: journalctl --user -u failuremode.service".to_string()
    }
}

/// Stops the installed background service and keeps it installed. Reports what is true
/// afterwards. It never looks for other processes to stop.
pub async fn stop_service(
    locations: &Locations,
    controller: &dyn ServiceController,
    server_url: &str,
    wait: WaitPolicy,
) -> ServiceActionReport {
    let mut report = ServiceActionReport {
        action: "stop",
        ok: false,
        service_installed: locations.service_file.exists(),
        service_loaded: None,
        companion_answers: false,
        service_file: locations.service_file.clone(),
        server: server_url.trim().trim_end_matches('/').to_string(),
        error: None,
        message: String::new(),
    };
    let url = report.server.clone();

    if !report.service_installed {
        report.companion_answers = probe_companion(server_url).await.answers;
        report.ok = !report.companion_answers;
        report.message = if report.companion_answers {
            format!(
                "No background service is installed, so there is nothing for this command to stop.\n\
                 Something still answers at {url}. {HAND_STARTED}"
            )
        } else {
            format!(
                "No background service is installed, and nothing answers at {url}. FailureMode is not running."
            )
        };
        return report;
    }

    // When the operating system cannot say whether it is running, ask it to stop anyway.
    let asked_to_stop = controller.is_loaded().unwrap_or(true);
    if asked_to_stop {
        if let Err(err) = controller.unload(&locations.service_file) {
            report.error = Some(err);
        }
    }

    // The service takes a moment to shut down. Look until it has, or until time is up.
    for attempt in 0..wait.attempts.max(1) {
        report.service_loaded = controller.is_loaded().ok();
        report.companion_answers = probe_companion(server_url).await.answers;
        if report.service_loaded == Some(false) && !report.companion_answers {
            break;
        }
        if report.error.is_some() {
            break;
        }
        if attempt + 1 < wait.attempts {
            tokio::time::sleep(wait.delay).await;
        }
    }

    let how_to_start = "It stays stopped, also after you log in again, until you run: failuremode start\n\
                        To take the service out altogether: failuremode uninstall";
    report.message = if let Some(err) = &report.error {
        format!(
            "The background service could not be stopped.\n\
             {err}\n\
             {}",
            if report.companion_answers {
                format!("FailureMode still answers at {url}.")
            } else {
                format!("Nothing answers at {url}, so it may not have been running.")
            }
        )
    } else if report.service_loaded == Some(true) {
        format!(
            "The stop command finished, but the operating system still lists the background service as running, and {} at {url}.\n\
             Try again in a moment, or use: failuremode uninstall",
            if report.companion_answers { "FailureMode still answers" } else { "nothing answers" }
        )
    } else if report.companion_answers {
        format!(
            "The background service is {}, but something still answers at {url}.\n\
             That is another copy of FailureMode. {HAND_STARTED}",
            if asked_to_stop { "stopped" } else { "installed and was already stopped" }
        )
    } else if report.service_loaded.is_none() {
        format!(
            "The stop command finished and nothing answers at {url}, but the operating system could not confirm that the service is stopped.\n\
             {how_to_start}"
        )
    } else if asked_to_stop {
        format!(
            "Stopped. The background service is still installed but no longer running, and nothing answers at {url}.\n\
             {how_to_start}"
        )
    } else {
        format!(
            "The background service is installed and was already stopped. Nothing answers at {url}.\n\
             To start it: failuremode start"
        )
    };
    report.ok = report.error.is_none()
        && report.service_loaded != Some(true)
        && !report.companion_answers;
    report
}

/// Starts the installed background service. Reports what is true afterwards.
pub async fn start_service(
    locations: &Locations,
    controller: &dyn ServiceController,
    server_url: &str,
    wait: WaitPolicy,
) -> ServiceActionReport {
    let mut report = ServiceActionReport {
        action: "start",
        ok: false,
        service_installed: locations.service_file.exists(),
        service_loaded: None,
        companion_answers: false,
        service_file: locations.service_file.clone(),
        server: server_url.trim().trim_end_matches('/').to_string(),
        error: None,
        message: String::new(),
    };
    let url = report.server.clone();

    if !report.service_installed {
        report.companion_answers = probe_companion(server_url).await.answers;
        report.message = format!(
            "No background service is installed, so there is nothing to start.\n\
             {}To run FailureMode in the background: {}\n\
             To run it in this terminal: {}",
            if report.companion_answers {
                format!("Something already answers at {url}, started another way.\n")
            } else {
                String::new()
            },
            install_command_for(&url),
            local_command_for(&url)
        );
        return report;
    }

    let was_loaded = controller.is_loaded().unwrap_or(false);
    if was_loaded {
        let probe = probe_companion(server_url).await;
        if probe.running {
            report.service_loaded = Some(true);
            report.companion_answers = true;
            report.ok = true;
            report.message = format!(
                "The background service is already running at {url} (version {}). Nothing changed.\n\
                 {}",
                probe.version.as_deref().unwrap_or("unknown"),
                open_hint(&url)
            );
            return report;
        }
    } else if let Err(err) = controller.load(&locations.service_file) {
        report.error = Some(err);
    }

    // Opening the database and the port takes a moment. Look until it answers.
    let mut version = None;
    for attempt in 0..wait.attempts.max(1) {
        report.service_loaded = controller.is_loaded().ok();
        let probe = probe_companion(server_url).await;
        report.companion_answers = probe.answers;
        if report.service_loaded == Some(true) && probe.running {
            version = probe.version;
            report.ok = true;
            break;
        }
        if report.error.is_some() {
            break;
        }
        if attempt + 1 < wait.attempts {
            tokio::time::sleep(wait.delay).await;
        }
    }

    let service_file = locations.show(&locations.service_file);
    report.message = if let Some(err) = &report.error {
        format!(
            "The background service could not be started.\n\
             {err}\n\
             The service file is {service_file}. To write it again: failuremode install"
        )
    } else if report.ok {
        format!(
            "Started. FailureMode is running in the background at {url} (version {}).\n\
             {}",
            version.as_deref().unwrap_or("unknown"),
            open_hint(&url)
        )
    } else if report.service_loaded == Some(true) {
        format!(
            "The background service is {}, but FailureMode does not answer at {url}.\n\
             {}\n\
             If you installed it on another port, add: --server http://127.0.0.1:<port>",
            if was_loaded { "loaded" } else { "started" },
            log_hint(locations)
        )
    } else {
        format!(
            "The start command finished, but the operating system does not list the background service as running.\n\
             {}\n\
             The service file is {service_file}. To write it again: failuremode install",
            log_hint(locations)
        )
    };
    report
}

// ---------------------------------------------------------------------------------------
// failuremode install
// ---------------------------------------------------------------------------------------

/// What answers at the background service's address before `install` loads it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum InstallAddress {
    /// Nothing answers there.
    Free,
    /// The installed background service itself. `install` stops it before it loads the
    /// new service file, so it is not in the way.
    InstalledService,
    /// A FailureMode companion that is not the installed service, such as
    /// `failuremode local` in a terminal.
    StartedByHand { version: Option<String> },
    /// Something that is not FailureMode holds the address.
    SomethingElse,
}

/// The address to reach a companion that binds `host` and `port`.
pub fn companion_url(host: &str, port: u16) -> String {
    let host = host.trim().trim_start_matches('[').trim_end_matches(']');
    let host = match host {
        "" | "0.0.0.0" => "127.0.0.1",
        "::" => "::1",
        other => other,
    };
    if host.contains(':') {
        format!("http://[{host}]:{port}")
    } else {
        format!("http://{host}:{port}")
    }
}

/// Finds out what answers at `server_url` before the service is loaded. A FailureMode
/// companion counts as the installed service only when the service file exists and the
/// operating system says the service is loaded.
pub async fn check_install_address(
    controller: &dyn ServiceController,
    service_file: &Path,
    server_url: &str,
) -> InstallAddress {
    let probe = probe_companion(server_url).await;
    if probe.running {
        let installed_service = service_file.exists() && controller.is_loaded() == Ok(true);
        return if installed_service {
            InstallAddress::InstalledService
        } else {
            InstallAddress::StartedByHand {
                version: probe.version.filter(|v| !v.is_empty()),
            }
        };
    }
    if probe.answers {
        return InstallAddress::SomethingElse;
    }
    // A program can hold the port without answering web requests.
    let socket = server_url.trim().trim_start_matches("http://").trim_end_matches('/');
    match tokio::time::timeout(
        Duration::from_millis(1000),
        tokio::net::TcpStream::connect(socket),
    )
    .await
    {
        Ok(Ok(_)) => InstallAddress::SomethingElse,
        _ => InstallAddress::Free,
    }
}

/// What `failuremode install` did, and what is true afterwards.
#[derive(Debug, Clone)]
pub struct InstallReport {
    pub outcome: DaemonInstallOutcome,
    /// What answered at the address before loading. `None` when loading was not asked for.
    pub address: Option<InstallAddress>,
    /// False when FailureMode is not running in the background afterwards and is not
    /// already running by hand at the same address.
    pub ok: bool,
    pub message: String,
}

/// Paths as `install` shows them to the person.
#[derive(Debug, Clone)]
pub struct InstallShown {
    pub database: String,
    pub log_folder: String,
}

/// Writes and loads the background service, then says plainly whether it runs. A
/// FailureMode started by hand at the same address, or another program there, is named
/// with the next step. Otherwise it waits for the service to answer.
pub async fn install_service(
    controller: &dyn ServiceController,
    spec: &DaemonInstallSpec,
    service_path_override: Option<&Path>,
    load_service: bool,
    wait: WaitPolicy,
    shown: &InstallShown,
) -> Result<InstallReport> {
    let url = companion_url(&spec.host, spec.port);
    let service_file = service_path_override
        .map(PathBuf::from)
        .unwrap_or_else(|| default_service_path().0);
    let address = if load_service {
        Some(check_install_address(controller, &service_file, &url).await)
    } else {
        None
    };
    // What answers now looks like the installed service. Its process id tells, after the
    // service is stopped and started again, whether it really was: a service that is
    // crashing can stay loaded while a copy started by hand holds the address.
    let pid_before = if address == Some(InstallAddress::InstalledService) {
        probe_companion(&url).await.pid
    } else {
        None
    };

    let outcome =
        install_daemon_with(controller, spec, service_path_override, false, load_service)?;

    let mut came_up = AfterLoad::Nothing;
    if outcome.loaded
        && matches!(
            address,
            Some(InstallAddress::Free | InstallAddress::InstalledService)
        )
    {
        for attempt in 0..wait.attempts.max(1) {
            let probe = probe_companion(&url).await;
            if probe.running {
                let version = probe.version.unwrap_or_default();
                if pid_before.is_some() && probe.pid == pid_before {
                    came_up = AfterLoad::SameCopyAsBefore(version);
                } else {
                    came_up = AfterLoad::Service(version);
                    break;
                }
            }
            if attempt + 1 < wait.attempts {
                tokio::time::sleep(wait.delay).await;
            }
        }
    }

    let waited = wait.delay * wait.attempts.max(1);
    let (ok, message) =
        install_message(&outcome, address.as_ref(), &url, shown, &came_up, waited);
    Ok(InstallReport {
        outcome,
        address,
        ok,
        message,
    })
}

/// What answered at the address after the service was loaded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AfterLoad {
    /// Nothing that is FailureMode answered in time.
    Nothing,
    /// The service answered, with this version.
    Service(String),
    /// Only the process that answered before the service was stopped and started again
    /// answered, with this version: it is not the service.
    SameCopyAsBefore(String),
}

/// The words `install` ends with. `came_up` is what answered after loading.
pub fn install_message(
    outcome: &DaemonInstallOutcome,
    address: Option<&InstallAddress>,
    url: &str,
    shown: &InstallShown,
    came_up: &AfterLoad,
    waited: Duration,
) -> (bool, String) {
    if let Some(err) = &outcome.load_error {
        return (
            false,
            format!(
                "The service file was written, but the service did not start.\n\
                 {err}\n\
                 To try again: failuremode start"
            ),
        );
    }
    if !outcome.loaded {
        return (
            true,
            "It was not started, because --no-load was given. To start it: failuremode start"
                .to_string(),
        );
    }
    let version = |v: Option<&str>| match v {
        Some(v) if !v.is_empty() => format!(" (version {v})"),
        _ => String::new(),
    };
    match address {
        Some(InstallAddress::StartedByHand { version: running }) => (
            true,
            format!(
                "FailureMode is already running at {url}{}, started by hand, not by the background service.\n\
                 The background service is installed. It cannot use that address while the other copy runs. It takes over by itself when that copy stops.\n\
                 The background service will use the database at {}.\n\
                 If you started the running copy with its own --db or --port, stop it (Ctrl-C in its terminal), then run failuremode install again with the same --db and --port.\n\
                 {}",
                version(running.as_deref()),
                shown.database,
                open_hint(url)
            ),
        ),
        Some(InstallAddress::SomethingElse) => (
            false,
            format!(
                "Another program, not FailureMode, is using {url}. The background service is installed, but it cannot start there while that program holds the address.\n\
                 To use another port, run failuremode install again with --port, for example: failuremode install --port 4400\n\
                 Other FailureMode commands then need the same address, given with --server."
            ),
        ),
        _ => match came_up {
            AfterLoad::Service(running) => (
                true,
                format!(
                    "FailureMode is running in the background at {url}{}. It starts by itself when you log in.\n\
                     To see how it is doing: failuremode status\n\
                     {}",
                    version(Some(running)),
                    open_hint(url)
                ),
            ),
            AfterLoad::SameCopyAsBefore(running) => (
                false,
                format!(
                    "The background service is installed, but it is not what answers at {url}.\n\
                     FailureMode answers there{}, but it is a copy started another way, such as by hand in a terminal: it kept answering while the background service was stopped and started again.\n\
                     The background service cannot use that address while the other copy runs. It takes over by itself when that copy stops.\n\
                     Next: stop the other copy (Ctrl-C in its terminal), then check with: failuremode status",
                    version(Some(running))
                ),
            ),
            AfterLoad::Nothing => (
                false,
                format!(
                    "The background service is installed and loaded, but FailureMode did not answer at {url} within {}.\n\
                     The reason is usually in the log folder: {}\n\
                     To see how it is doing: failuremode status",
                    match waited.as_secs().max(1) {
                        1 => "1 second".to_string(),
                        secs => format!("{secs} seconds"),
                    },
                    shown.log_folder
                ),
            ),
        },
    }
}

// ---------------------------------------------------------------------------------------
// failuremode remove
// ---------------------------------------------------------------------------------------

/// What happened to one thing `failuremode remove` looks after.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemStatus {
    Removed,
    NotFound,
    Kept,
    Failed,
    /// Dry run only.
    WouldRemove,
    /// Dry run only.
    WouldKeep,
}

impl ItemStatus {
    fn label(self) -> &'static str {
        match self {
            ItemStatus::Removed => "removed",
            ItemStatus::NotFound => "not found",
            ItemStatus::Kept => "kept",
            ItemStatus::Failed => "failed",
            ItemStatus::WouldRemove => "would remove",
            ItemStatus::WouldKeep => "would keep",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RemoveItem {
    pub name: String,
    pub status: ItemStatus,
    pub detail: String,
}

/// The checklist `failuremode remove` ends with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RemoveReport {
    pub dry_run: bool,
    /// False when any item failed.
    pub ok: bool,
    pub items: Vec<RemoveItem>,
    /// What the command cannot do itself, with the exact command where there is one.
    pub leftovers: Vec<String>,
    /// True when something still answers at the companion's address afterwards.
    pub companion_still_answers: bool,
}

/// The choices made on the command line, or at the prompts, for `failuremode remove`.
#[derive(Debug, Clone)]
pub struct RemoveOptions {
    pub dry_run: bool,
    pub delete_data: bool,
    /// The path of the running program: it recognises its own hooks, and the last step
    /// tells the person how to delete it.
    pub binary_path: String,
    pub server_url: String,
}

fn item(name: &str, status: ItemStatus, detail: String) -> RemoveItem {
    RemoveItem {
        name: name.to_string(),
        status,
        detail,
    }
}

/// Refuses to delete anything that is not a named folder inside the home folder.
fn remove_folder(locations: &Locations, folder: &Path) -> Result<(), String> {
    let inside_home = folder
        .strip_prefix(&locations.home)
        .is_ok_and(|rest| rest.components().count() >= 1);
    if !inside_home || locations.home.parent().is_none() {
        return Err(format!(
            "{} is not a folder inside the home folder, so it was left alone",
            folder.display()
        ));
    }
    fs::remove_dir_all(folder).map_err(|err| err.to_string())
}

fn claude_settings_backups(settings_file: &Path) -> Vec<PathBuf> {
    let (Some(parent), Some(name)) = (settings_file.parent(), settings_file.file_name()) else {
        return Vec::new();
    };
    let prefix = format!("{}.failuremode", name.to_string_lossy());
    let mut backups: Vec<PathBuf> = fs::read_dir(parent)
        .map(|entries| {
            entries
                .filter_map(|entry| entry.ok().map(|e| e.path()))
                .filter(|path| {
                    path.file_name()
                        .map(|n| n.to_string_lossy())
                        .is_some_and(|n| n.starts_with(&prefix) && n.ends_with(".bak"))
                })
                .collect()
        })
        .unwrap_or_default();
    backups.sort();
    backups
}

/// Takes FailureMode off this computer, in order: the background service, the Claude Code
/// hooks, the settings folder, and the data folder when `delete_data` is set. With
/// `dry_run` it only says what it would do. Every item ends up on the checklist.
pub async fn remove_everything(
    locations: &Locations,
    controller: &dyn ServiceController,
    options: &RemoveOptions,
) -> RemoveReport {
    let dry_run = options.dry_run;
    let mut items = Vec::new();

    // 1. The background service.
    let service_file = locations.show(&locations.service_file);
    items.push(if !locations.service_file.exists() {
        item(
            "Background service",
            ItemStatus::NotFound,
            format!("no service file at {service_file}"),
        )
    } else if dry_run {
        let running = match controller.is_loaded() {
            Ok(true) => "it is running, so it would be stopped first",
            Ok(false) => "it is not running",
            Err(_) => "it would be stopped first if it is running",
        };
        item(
            "Background service",
            ItemStatus::WouldRemove,
            format!("{service_file} ({running})"),
        )
    } else {
        match uninstall_daemon_with(controller, Some(&locations.service_file), true) {
            Ok(outcome) if outcome.removed => item(
                "Background service",
                ItemStatus::Removed,
                match outcome.cleanup_warning {
                    Some(warning) => format!("stopped, and {service_file} deleted ({warning})"),
                    None => format!("stopped, and {service_file} deleted"),
                },
            ),
            Ok(outcome) => item(
                "Background service",
                ItemStatus::Failed,
                format!(
                    "it could not be stopped, so {service_file} was left in place: {}",
                    outcome
                        .unload_error
                        .unwrap_or_else(|| "no reason given".to_string())
                ),
            ),
            Err(err) => item("Background service", ItemStatus::Failed, format!("{err:#}")),
        }
    });

    // 2. The Claude Code hooks.
    let settings_file = locations.show(&locations.claude_settings);
    items.push(
        match count_failuremode_claude_hooks(&locations.claude_settings, &options.binary_path) {
            Err(err) => item("Claude Code hooks", ItemStatus::Failed, format!("{err:#}")),
            Ok(0) => item(
                "Claude Code hooks",
                ItemStatus::NotFound,
                format!("no FailureMode hooks in {settings_file}"),
            ),
            Ok(hooks) if dry_run => item(
                "Claude Code hooks",
                ItemStatus::WouldRemove,
                format!(
                    "{} in {settings_file} (a backup is written first, and your other hooks stay)",
                    plural(hooks as i64, "hook")
                ),
            ),
            Ok(_) => match disconnect_claude_settings(&locations.claude_settings, &options.binary_path)
            {
                Ok(result) => item(
                    "Claude Code hooks",
                    ItemStatus::Removed,
                    format!(
                        "{} taken out of {settings_file}{}",
                        plural(result.removed as i64, "hook"),
                        result
                            .backup_path
                            .map(|backup| format!(" (backup: {})", locations.show(&backup)))
                            .unwrap_or_default()
                    ),
                ),
                Err(err) => item("Claude Code hooks", ItemStatus::Failed, format!("{err:#}")),
            },
        },
    );

    // The copies `connect` and `disconnect` made of the Claude settings are the person's
    // safety net, so they are kept and pointed out.
    let backups = claude_settings_backups(&locations.claude_settings);
    items.push(if backups.is_empty() {
        item(
            "Claude backups",
            ItemStatus::NotFound,
            format!("no backup copies beside {settings_file}"),
        )
    } else {
        item(
            "Claude backups",
            if dry_run { ItemStatus::WouldKeep } else { ItemStatus::Kept },
            format!(
                "{} of your Claude Code settings beside the file. To delete {}: rm {}.failuremode*.bak",
                if backups.len() == 1 {
                    "1 backup copy".to_string()
                } else {
                    format!("{} backup copies", backups.len())
                },
                if backups.len() == 1 { "it" } else { "them" },
                path_for_command(locations, &locations.claude_settings)
            ),
        )
    });

    // 3. The settings folder. Read it first: it may say the database lives somewhere else.
    let config = read_config_file(&locations.config_file()).ok().flatten();
    let database_elsewhere = database_outside_data_dir(locations, config.as_ref());
    let config_dir = locations.show(&locations.config_dir);
    items.push(if !locations.config_dir.exists() {
        item(
            "Settings",
            ItemStatus::NotFound,
            format!("no folder at {config_dir}"),
        )
    } else if dry_run {
        item("Settings", ItemStatus::WouldRemove, config_dir)
    } else {
        match remove_folder(locations, &locations.config_dir) {
            Ok(()) => item("Settings", ItemStatus::Removed, format!("{config_dir} deleted")),
            Err(err) => item("Settings", ItemStatus::Failed, format!("{config_dir}: {err}")),
        }
    });

    // 4. The data folder: only when asked, and never under a companion that is still running.
    let data_dir = locations.show(&locations.data_dir);
    let data_size = human_size(dir_size(&locations.data_dir));
    let still_running = probe_companion(&options.server_url).await.answers;
    items.push(if !locations.data_dir.exists() {
        item("Data", ItemStatus::NotFound, format!("no folder at {data_dir}"))
    } else if !options.delete_data {
        item(
            "Data",
            if dry_run { ItemStatus::WouldKeep } else { ItemStatus::Kept },
            format!(
                "{data_dir} ({data_size}: the database, session buffers and logs). To delete it too: failuremode remove --delete-data"
            ),
        )
    } else if dry_run {
        item(
            "Data",
            ItemStatus::WouldRemove,
            format!("{data_dir} ({data_size}: the database, session buffers and logs). This cannot be undone"),
        )
    } else if still_running {
        item(
            "Data",
            ItemStatus::Failed,
            format!(
                "{data_dir} was not deleted, because a companion still answers at {}. Stop it, then run this command again",
                options.server_url.trim_end_matches('/')
            ),
        )
    } else {
        match remove_folder(locations, &locations.data_dir) {
            Ok(()) => item("Data", ItemStatus::Removed, format!("{data_dir} deleted ({data_size})")),
            Err(err) => item("Data", ItemStatus::Failed, format!("{data_dir}: {err}")),
        }
    });

    // What is left for the person to do.
    let mut leftovers = Vec::new();
    if still_running {
        leftovers.push(format!(
            "A companion still answers at {}. {HAND_STARTED}",
            options.server_url.trim_end_matches('/')
        ));
    }
    if let Some(database) = database_elsewhere {
        leftovers.push(format!(
            "Your settings kept the database outside the data folder. Delete it when you no longer want it: rm {}",
            path_for_command(locations, &database)
        ));
    }
    leftovers.push(
        "If you wrapped an MCP server with `failuremode connect mcp`, undo that before you delete the program: failuremode disconnect mcp --config <file>"
            .to_string(),
    );
    leftovers.push(
        "If you added the Claude Code plugin: claude plugin uninstall failuremode".to_string(),
    );
    leftovers.push(
        "If you pointed an agent at `failuremode proxy`, unset ANTHROPIC_BASE_URL, OPENAI_BASE_URL and XAI_BASE_URL wherever you set them (for example in ~/.zshrc)."
            .to_string(),
    );
    leftovers.push(format!(
        "Delete the program itself: rm {}",
        path_for_command(locations, Path::new(&options.binary_path))
    ));

    RemoveReport {
        dry_run,
        ok: items.iter().all(|i| i.status != ItemStatus::Failed),
        items,
        leftovers,
        companion_still_answers: still_running,
    }
}

/// The checklist and the leftovers, in plain words.
pub fn render_remove(report: &RemoveReport) -> String {
    let mut out = String::new();
    out.push_str(if report.dry_run {
        "Dry run: nothing was changed. This is what `failuremode remove` would do.\n\n"
    } else if report
        .items
        .iter()
        .all(|entry| entry.status == ItemStatus::NotFound)
    {
        "There was nothing to remove. FailureMode has no service, hooks, settings or data on this computer.\n\n"
    } else if report.ok && report.companion_still_answers {
        "FailureMode was taken off this computer, but a companion is still running. See step 1 under \"Left for you to do\".\n\n"
    } else if report.ok {
        "FailureMode was taken off this computer.\n\n"
    } else {
        "FailureMode was only partly removed. See the items marked failed.\n\n"
    });
    for entry in &report.items {
        out.push_str(&format!(
            "  {:<13} {:<20} {}\n",
            entry.status.label(),
            entry.name,
            entry.detail
        ));
    }
    out.push_str(if report.dry_run {
        "\nAfterwards these would be left for you to do:\n"
    } else {
        "\nLeft for you to do:\n"
    });
    for (index, leftover) in report.leftovers.iter().enumerate() {
        out.push_str(&format!("  {}. {leftover}\n", index + 1));
    }
    out
}

/// The answers given at the `failuremode remove` prompts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RemoveConsent {
    pub proceed: bool,
    pub delete_data: bool,
}

fn ask_yes_no(input: &mut dyn BufRead, output: &mut dyn Write, question: &str) -> Result<bool> {
    write!(output, "{question} [y/N] ")?;
    output.flush()?;
    let mut answer = String::new();
    input.read_line(&mut answer)?;
    Ok(matches!(
        answer.trim().to_ascii_lowercase().as_str(),
        "y" | "yes"
    ))
}

/// Asks before removing anything, and asks separately about the data, naming the folder and
/// its size. Anything other than `y` or `yes` means no.
pub fn confirm_removal(
    input: &mut dyn BufRead,
    output: &mut dyn Write,
    locations: &Locations,
    delete_data_flag: bool,
) -> Result<RemoveConsent> {
    writeln!(
        output,
        "This takes FailureMode off this computer: the background service, the Claude Code hooks, and the settings in {}.",
        locations.show(&locations.config_dir)
    )?;
    if !ask_yes_no(input, output, "Go ahead?")? {
        return Ok(RemoveConsent {
            proceed: false,
            delete_data: false,
        });
    }

    let mut delete_data = delete_data_flag;
    if !delete_data && locations.data_dir.exists() {
        writeln!(
            output,
            "Your data is in {} ({}): the database, session buffers and logs. Deleting it cannot be undone.",
            locations.show(&locations.data_dir),
            human_size(dir_size(&locations.data_dir))
        )?;
        delete_data = ask_yes_no(input, output, "Delete the data too?")?;
    }
    Ok(RemoveConsent {
        proceed: true,
        delete_data,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spans_and_sizes_read_like_words() {
        let minutes = chrono::Duration::minutes;
        assert_eq!(human_span(chrono::Duration::seconds(20)), "less than a minute");
        assert_eq!(human_span(minutes(1)), "1 minute");
        assert_eq!(human_span(minutes(30)), "30 minutes");
        assert_eq!(human_span(minutes(120)), "2 hours");
        assert_eq!(human_span(minutes(90)), "1 hour 30 minutes");
        assert_eq!(human_span(minutes(24 * 60)), "1 day");
        assert_eq!(human_span(minutes(5 * 24 * 60 + 60)), "5 days");

        assert_eq!(human_size(0), "0 bytes");
        assert_eq!(human_size(1), "1 byte");
        assert_eq!(human_size(340 * 1024), "340 KB");
        assert_eq!(human_size(1024 * 1024 + 200 * 1024), "1.2 MB");
        assert_eq!(human_size(3 * 1024 * 1024 * 1024), "3.0 GB");
    }

    #[test]
    fn paths_are_shown_from_the_home_folder_and_quoted_only_when_needed() {
        let locations = Locations::under_home(Path::new("/Users/you"));
        assert_eq!(locations.show(&locations.data_dir), "~/.failuremode");
        assert_eq!(locations.show(Path::new("/opt/failuremode")), "/opt/failuremode");
        assert_eq!(locations.show(Path::new("/Users/you")), "~");

        assert_eq!(
            path_for_command(&locations, Path::new("/Users/you/.cargo/bin/failuremode")),
            "~/.cargo/bin/failuremode"
        );
        assert_eq!(
            path_for_command(&locations, Path::new("/Users/you/My Tools/failuremode")),
            "'/Users/you/My Tools/failuremode'"
        );
        assert_eq!(shell_quote("it's here"), "'it'\\''s here'");
    }

    #[test]
    fn a_hub_address_is_shown_without_anything_secret() {
        assert_eq!(
            address_without_secrets("https://user:pass@hub.example.com:8443/path?key=abc"),
            "https://hub.example.com:8443"
        );
        assert_eq!(
            address_without_secrets("http://127.0.0.1:4319"),
            "http://127.0.0.1:4319"
        );
        assert_eq!(
            address_without_secrets("not a url"),
            "an address that could not be read"
        );
    }

    #[test]
    fn only_folders_inside_the_home_folder_are_ever_deleted() {
        let locations = Locations::under_home(Path::new("/Users/you"));
        assert!(remove_folder(&locations, Path::new("/Users/you")).is_err());
        assert!(remove_folder(&locations, Path::new("/")).is_err());
        assert!(remove_folder(&locations, Path::new("/etc")).is_err());

        let at_root = Locations::under_home(Path::new("/"));
        assert!(remove_folder(&at_root, &at_root.data_dir).is_err());
    }
}

#[cfg(test)]
mod start_command_tests {
    use super::{install_command_for, local_command_for};

    #[test]
    fn the_start_commands_name_the_port_only_when_it_is_not_the_default() {
        for default in ["http://127.0.0.1:4318", "http://127.0.0.1:4318/", "http://localhost:4318"] {
            assert_eq!(local_command_for(default), "failuremode local");
            assert_eq!(install_command_for(default), "failuremode install");
        }
        assert_eq!(local_command_for("http://127.0.0.1:4949"), "failuremode local --port 4949");
        assert_eq!(install_command_for("http://127.0.0.1:4949/"), "failuremode install --port 4949");
        assert_eq!(local_command_for("http://example.internal"), "failuremode local");
        assert_eq!(local_command_for("https://hub.example.internal:8443"), "failuremode local");
    }
}
