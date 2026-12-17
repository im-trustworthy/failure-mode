use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::{DateTime, Utc};
use fm_capture::claude_hook::{
    enabled_failuremode_plugin, inspect_claude_hooks, read_hook_status, HookPaths,
};
use fm_core::{RunIdentity, UnredactedRun};
use fm_redact::Redactor;
use fm_store::{find_loose_permissions, SqliteStore, Store};
use serde::Serialize;
use serde_json::json;

use crate::config::FileConfig;
use crate::lifecycle::pause::{self, PauseReading};
use crate::lifecycle::{not_recorded_so_far, pause_disagreement, CompanionProbe};
use crate::state::SystemProblem;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum CheckStatus {
    Pass,
    /// Worth knowing, and nothing is wrong: an optional part that is not set up.
    Info,
    /// FailureMode works, but something needs a look.
    Warn,
    Fail,
}

impl CheckStatus {
    /// The tag printed in front of a check.
    pub fn badge(&self) -> &'static str {
        match self {
            Self::Pass => "[PASS]",
            Self::Info => "[INFO]",
            Self::Warn => "[WARN]",
            Self::Fail => "[FAIL]",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct DiagnosticCheck {
    pub name: String,
    pub status: CheckStatus,
    pub detail: String,
}

/// The one-line verdict at the end of `failuremode doctor`.
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Overall {
    /// Every check passed.
    Healthy,
    /// Nothing failed, but at least one check is a warning: FailureMode has a problem of its
    /// own, runs are waiting or were given up on, capture is paused, or a part is not running.
    NeedsAttention,
    /// At least one check failed.
    IssuesDetected,
}

/// Who reads runs a second time, in the words the dashboard uses: the built-in rule check,
/// a model, or both. The machine name of each (`deterministic_replay`, `anthropic`) stays in
/// the health report for programs.
fn second_review_words(provider: &str) -> Option<String> {
    let parts: Vec<String> = provider
        .split('+')
        .map(|part| part.trim().trim_end_matches(":error").to_string())
        .filter(|part| !part.is_empty())
        .map(|part| {
            if part == "deterministic_replay" {
                "the built-in rule check".to_string()
            } else {
                format!("a model ({part})")
            }
        })
        .collect();
    (!parts.is_empty()).then(|| parts.join(" and "))
}

/// FailureMode did not answer at the address `failuremode doctor` asked. Every other line of
/// the report matters less than this one, so it is said first and again in the verdict.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct NotRunning {
    /// The address that was asked.
    pub address: String,
    /// True when something answers there, but it is not FailureMode.
    pub something_else_answers: bool,
    /// The command that starts FailureMode on this computer: `failuremode start` when a
    /// background service is installed, `failuremode local` otherwise.
    pub start_command: String,
}

impl NotRunning {
    /// How it is known, as part of a sentence.
    fn why(&self) -> String {
        if self.something_else_answers {
            format!("something else answers at {}", self.address)
        } else {
            format!("nothing answers at {}", self.address)
        }
    }

    /// What is wrong, as one sentence without a full stop.
    fn what(&self) -> String {
        format!("FailureMode is not running: {}", self.why())
    }

    /// What to do about it, as one sentence without a full stop.
    fn what_to_do(&self) -> String {
        if self.something_else_answers {
            "If FailureMode listens on another address, run `failuremode doctor --server <that address>`. Otherwise start it on a free port with `failuremode local --port <port>`".to_string()
        } else {
            format!("To start it, run `{}`", self.start_command)
        }
    }

    /// The lines printed above the checks.
    pub fn lines(&self) -> Vec<String> {
        vec![format!("{}.", self.what()), format!("{}.", self.what_to_do())]
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct DoctorReport {
    pub version: String,
    /// True only when every check passed. A warning makes this false.
    pub healthy: bool,
    pub overall: Overall,
    /// Set when FailureMode did not answer. The `overall` value keeps its three meanings;
    /// this says the most important thing about a report that is not healthy.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub not_running: Option<NotRunning>,
    /// The names of the checks that are warnings.
    pub warnings: Vec<String>,
    /// The names of the checks that failed.
    pub failures: Vec<String>,
    pub checks: Vec<DiagnosticCheck>,
}

impl DoctorReport {
    fn from_checks(checks: Vec<DiagnosticCheck>) -> Self {
        let named = |status: CheckStatus| -> Vec<String> {
            checks
                .iter()
                .filter(|check| check.status == status)
                .map(|check| check.name.clone())
                .collect()
        };
        let warnings = named(CheckStatus::Warn);
        let failures = named(CheckStatus::Fail);
        let overall = if !failures.is_empty() {
            Overall::IssuesDetected
        } else if !warnings.is_empty() {
            Overall::NeedsAttention
        } else {
            Overall::Healthy
        };
        Self {
            version: env!("CARGO_PKG_VERSION").to_string(),
            healthy: overall == Overall::Healthy,
            overall,
            not_running: None,
            warnings,
            failures,
            checks,
        }
    }

    /// True when a check failed. `failuremode doctor` exits with a failure code only then,
    /// as it always has; a warning changes the verdict line, not the exit code.
    pub fn has_failures(&self) -> bool {
        !self.failures.is_empty()
    }

    /// The last line `failuremode doctor` prints.
    pub fn overall_line(&self) -> String {
        let count = |names: &[String], one: &str, many: &str| {
            format!(
                "{} {} ({})",
                names.len(),
                if names.len() == 1 { one } else { many },
                names.join(", ")
            )
        };
        if let Some(not_running) = &self.not_running {
            // The check that found this out is already said. Only the others are listed.
            let others = |names: &[String]| -> Vec<String> {
                names
                    .iter()
                    .filter(|name| name.as_str() != "daemon_liveness")
                    .cloned()
                    .collect()
            };
            let failures = others(&self.failures);
            let warnings = others(&self.warnings);
            let rest = match (failures.is_empty(), warnings.is_empty()) {
                (true, true) => String::new(),
                (true, false) => format!(
                    " Also, {}: see the lines marked [WARN].",
                    count(&warnings, "check needs a look", "checks need a look")
                ),
                (false, true) => format!(
                    " Also, {}: see the lines marked [FAIL].",
                    count(&failures, "check failed", "checks failed")
                ),
                (false, false) => format!(
                    " Also, {}, and {}: see the lines marked [FAIL] and [WARN].",
                    count(&failures, "check failed", "checks failed"),
                    count(&warnings, "needs a look", "need a look")
                ),
            };
            return format!(
                "Overall status: NOT RUNNING: {}. {}.{rest}",
                not_running.why(),
                not_running.what_to_do()
            );
        }
        match self.overall {
            Overall::Healthy => "Overall status: HEALTHY".to_string(),
            Overall::NeedsAttention => format!(
                "Overall status: NEEDS ATTENTION: {}. See the lines marked [WARN].",
                count(&self.warnings, "check needs a look", "checks need a look")
            ),
            Overall::IssuesDetected if self.warnings.is_empty() => format!(
                "Overall status: ISSUES DETECTED: {}. See the lines marked [FAIL].",
                count(&self.failures, "check failed", "checks failed")
            ),
            Overall::IssuesDetected => format!(
                "Overall status: ISSUES DETECTED: {}, and {}. See the lines marked [FAIL] and [WARN].",
                count(&self.failures, "check failed", "checks failed"),
                count(&self.warnings, "needs a look", "need a look")
            ),
        }
    }
}

/// Everything `failuremode doctor` looks at, so a test can point every part at a scratch
/// folder and never read the real home folder.
#[derive(Debug, Clone, Copy)]
pub struct DoctorInputs<'a> {
    pub server_url: &'a str,
    pub db_path: &'a str,
    /// `~/.claude/settings.json`.
    pub claude_settings_path: &'a Path,
    pub config_path: Option<&'a Path>,
    pub max_db_mb: u64,
    /// The FailureMode data folder (`~/.failuremode`), where the pause file and the delivery
    /// record are. `None` skips the checks that read it.
    pub data_dir: Option<&'a Path>,
    /// The file `failuremode install` writes. When it exists, the way to start FailureMode
    /// is `failuremode start`. `None` means no background service is looked for.
    pub service_file: Option<&'a Path>,
    /// How times are written in the lines of the report.
    pub times: TimeStyle,
    /// The hub given with `--sync-to`, as `failuremode local` takes it. It comes before the
    /// `hub_url` in config.toml, as it does for the companion.
    pub sync_to: Option<&'a str>,
    /// The sync key given with `--sync-api-key`. It comes before `enroll_token`.
    pub sync_key: Option<&'a str>,
}

/// How a moment is written in a check's line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TimeStyle {
    /// This computer's clock, written the way `failuremode status` writes it:
    /// `2026-03-01 15:04`. For a person reading the terminal.
    #[default]
    Local,
    /// `2026-03-01 15:04 UTC`. For `--json`, so the same report reads the same anywhere.
    Utc,
}

/// A path as a person would write it: `~/...` when it is inside the home folder.
fn shown(path: &Path) -> String {
    let home = std::env::var_os("HOME").filter(|h| !h.is_empty()).map(PathBuf::from);
    match home.as_deref().and_then(|home| path.strip_prefix(home).ok()) {
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    }
}

fn default_data_dir() -> Option<PathBuf> {
    let home = std::env::var_os("HOME").filter(|h| !h.is_empty())?;
    Some(PathBuf::from(home).join(".failuremode"))
}

/// [`run_doctor_with`] for this computer: the data folder is `$HOME/.failuremode`, and the
/// background service is looked for where `failuremode install` puts it.
#[allow(clippy::too_many_arguments)]
pub async fn run_doctor(
    server_url: &str,
    db_path: &str,
    claude_settings_path: &Path,
    config_path: Option<&Path>,
    max_db_mb: u64,
    times: TimeStyle,
    sync_to: Option<&str>,
    sync_key: Option<&str>,
) -> DoctorReport {
    let data_dir = default_data_dir();
    let service_file = std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(|home| crate::daemon::service_path_under(Path::new(&home)).0);
    run_doctor_with(DoctorInputs {
        server_url,
        db_path,
        claude_settings_path,
        config_path,
        max_db_mb,
        data_dir: data_dir.as_deref(),
        service_file: service_file.as_deref(),
        times,
        sync_to,
        sync_key,
    })
    .await
}

/// Runs the `failuremode doctor` diagnostic suite:
/// 1. Local/target daemon liveness (`GET /healthz`)
/// 2. Problems the running server reports about itself (failing alerts, sync, dropped runs)
/// 3. Synthetic redaction self-test (private key + mnemonic scrubbed, public address preserved)
/// 4. Whether another account on this computer can read the data folder or the database,
///    then SQLite WAL health, DB size vs. budget, and SHA-256 audit chain integrity
/// 5. Whether Claude Code is connected, by hooks, by the plugin, or by both at once
/// 6. Whether capture is paused, and what was not recorded while it was
/// 7. Runs waiting to be sent, and runs given up on (only once a delivery record exists)
/// 8. Config file (`config.toml`) & optional Hub reachability
/// 9. Binary path & runtime metadata
pub async fn run_doctor_with(inputs: DoctorInputs<'_>) -> DoctorReport {
    let DoctorInputs {
        server_url,
        db_path,
        claude_settings_path,
        config_path,
        max_db_mb,
        data_dir,
        service_file,
        times,
        sync_to,
        sync_key,
    } = inputs;
    let mut checks = Vec::new();
    let mut not_running: Option<NotRunning> = None;
    let start_command = if service_file.is_some_and(Path::exists) {
        "failuremode start".to_string()
    } else {
        crate::lifecycle::local_command_for(server_url)
    };
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(2))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());

    // What the running server says about the pause switch, for the capture check below.
    let server_base = server_url.trim().trim_end_matches('/').to_string();
    let mut companion = CompanionProbe {
        url: server_base.clone(),
        answers: false,
        running: false,
        version: None,
        mode: None,
        capture_paused: None,
        sync_enabled: None,
        problems: Vec::new(),
        pid: None,
    };

    // 1. Daemon liveness check
    let health_url = format!("{server_base}/healthz");
    let mut alerts_carry_a_link: Option<bool> = None;
    match client.get(&health_url).send().await {
        Ok(resp) if resp.status().is_success() => {
            let body: serde_json::Value = resp.json().await.unwrap_or(serde_json::Value::Null);
            companion.answers = true;
            // Anything can answer 200 on a port. Only a FailureMode health report counts.
            companion.running = body["status"].as_str() == Some("ok");
            if companion.running {
                let kind = match body["mode"].as_str() {
                    Some("local") => "the companion on this computer",
                    Some("server") => "a team hub",
                    _ => "FailureMode",
                };
                let review = second_review_words(body["critic_provider"].as_str().unwrap_or(""));
                companion.version = body["version"].as_str().map(str::to_string);
                companion.mode = body["mode"].as_str().map(str::to_string);
                companion.capture_paused = body["capture_paused"].as_bool();
                companion.sync_enabled = body["sync_enabled"].as_bool();
                alerts_carry_a_link = body["alerts_carry_a_link"].as_bool();
                checks.push(DiagnosticCheck {
                    name: "daemon_liveness".to_string(),
                    status: CheckStatus::Pass,
                    detail: match review {
                        Some(review) => format!("Reachable at {health_url}: {kind}, second review by {review}"),
                        // A hub tells its second review only to a caller with a key.
                        None => format!("Reachable at {health_url}: {kind}"),
                    },
                });
                checks.push(system_problems_check(&body, times));
            } else {
                let stopped = NotRunning {
                    address: server_base.clone(),
                    something_else_answers: true,
                    start_command: start_command.to_string(),
                };
                checks.push(DiagnosticCheck {
                    name: "daemon_liveness".to_string(),
                    status: CheckStatus::Warn,
                    detail: format!(
                        "{}: {health_url} did not return a FailureMode health report. {}.",
                        stopped.what(),
                        stopped.what_to_do()
                    ),
                });
                not_running = Some(stopped);
            }
        }
        Ok(resp) => {
            companion.answers = true;
            let stopped = NotRunning {
                address: server_base.clone(),
                something_else_answers: true,
                start_command: start_command.to_string(),
            };
            checks.push(DiagnosticCheck {
                name: "daemon_liveness".to_string(),
                status: CheckStatus::Fail,
                detail: format!(
                    "{}: {health_url} returned HTTP {}. {}.",
                    stopped.what(),
                    resp.status(),
                    stopped.what_to_do()
                ),
            });
            not_running = Some(stopped);
        }
        Err(err) => {
            let stopped = NotRunning {
                address: server_base.clone(),
                something_else_answers: false,
                start_command: start_command.to_string(),
            };
            let slow = if err.is_timeout() {
                " within 2 seconds"
            } else {
                ""
            };
            checks.push(DiagnosticCheck {
                name: "daemon_liveness".to_string(),
                status: CheckStatus::Warn,
                detail: format!("{}{slow}. {}.", stopped.what(), stopped.what_to_do()),
            });
            not_running = Some(stopped);
        }
    }

    // 2. Synthetic redaction self-test
    checks.push(run_redaction_self_test());

    // 3. Who else can read the data. Looked at before the database is opened, because
    //    opening it makes its files private again.
    if let Some(check) = data_permissions_check(data_dir, db_path) {
        checks.push(check);
    }

    // 4. SQLite WAL, disk budget & SHA-256 audit chain integrity
    if Path::new(db_path).exists() || db_path == ":memory:" {
        match SqliteStore::connect(db_path).await {
            Ok(store) => match (store.storage_stats().await, store.verify_audit_chain().await) {
                (Ok(stats), Ok(chain_ok)) => {
                    let size_mb = stats.db_size_bytes as f64 / (1024.0 * 1024.0);
                    let over_budget = max_db_mb > 0 && stats.db_size_bytes > max_db_mb * 1024 * 1024;
                    let status = if !chain_ok {
                        CheckStatus::Fail
                    } else if over_budget {
                        CheckStatus::Warn
                    } else {
                        CheckStatus::Pass
                    };
                    checks.push(DiagnosticCheck {
                        name: "sqlite_and_audit_chain".to_string(),
                        status,
                        detail: format!(
                            "journal={}, size={size_mb:.2}MB (cap={max_db_mb}MB), runs={}, pending_outbox={}, audit_events={}, chain_valid={chain_ok}",
                            stats.journal_mode,
                            stats.run_count,
                            stats.pending_outbox_count,
                            stats.audit_event_count,
                        ),
                    });
                }
                (Err(e), _) | (_, Err(e)) => {
                    checks.push(DiagnosticCheck {
                        name: "sqlite_and_audit_chain".to_string(),
                        status: CheckStatus::Fail,
                        detail: format!("Failed inspecting SQLite store at '{db_path}': {e}"),
                    });
                }
            },
            Err(e) => {
                checks.push(DiagnosticCheck {
                    name: "sqlite_and_audit_chain".to_string(),
                    status: CheckStatus::Fail,
                    detail: format!("Failed opening SQLite store at '{db_path}': {e}"),
                });
            }
        }
    } else {
        checks.push(DiagnosticCheck {
            name: "sqlite_and_audit_chain".to_string(),
            status: CheckStatus::Warn,
            detail: format!(
                "Database '{db_path}' does not exist yet (will be created on first `failuremode local` start)"
            ),
        });
    }

    // 4. Claude Code: hooks in the settings file, the plugin, or both
    checks.push(claude_connection_check(claude_settings_path));

    if let Some(data_dir) = data_dir {
        // 5. The pause switch
        checks.push(capture_check(
            &pause::pause_file_in(data_dir),
            &companion,
            Utc::now(),
            times,
        ));

        // 6. Runs waiting to be sent, and runs given up on
        if let Some(check) =
            hook_delivery_check(&HookPaths::under(data_dir), Utc::now(), times, &start_command)
        {
            checks.push(check);
        }
    }

    // A hub cannot know the address its team opens it at, so until someone sets one its
    // alerts have no link. That is worth knowing and is not a fault.
    if companion.mode.as_deref() == Some("server") && alerts_carry_a_link == Some(false) {
        checks.push(alert_links_check());
    }

    // 7. Config file & optional Hub reachability
    match FileConfig::load_with_env_overrides(config_path) {
        Ok(cfg) => {
            // The hub and key the companion uses: those given when it was started come
            // before those in config.toml, as `failuremode local` chooses them.
            let given = |value: Option<&str>| {
                value.map(str::trim).filter(|v| !v.is_empty()).map(str::to_string)
            };
            let key_given = given(sync_key);
            let key_from_flag = key_given.is_some();
            let hub = given(sync_to).or_else(|| given(cfg.hub_url.as_deref()));
            let key = key_given.or_else(|| given(cfg.enroll_token.as_deref()));
            if let Some(hub) = hub {
                checks.push(hub_sync_check(&client, &hub, key.as_deref(), key_from_flag).await);
            } else if companion.sync_enabled == Some(true) {
                // Started with `--sync-to`: the hub is real, but no file names it, so this
                // command cannot reach it. A sync that fails shows under `system_problems`.
                checks.push(DiagnosticCheck {
                    name: "config_and_hub_sync".to_string(),
                    status: CheckStatus::Pass,
                    detail: format!(
                        "Config valid. The companion at {server_base} sends its runs to a hub that was set when it was started (`--sync-to`), not in config.toml, so the hub itself was not checked here. \
                         To check the hub and its sync key, run doctor with the same --sync-to and --sync-api-key, or the same FAILUREMODE_SYNC_TO and FAILUREMODE_SYNC_API_KEY"
                    ),
                });
            } else {
                checks.push(DiagnosticCheck {
                    name: "config_and_hub_sync".to_string(),
                    status: CheckStatus::Pass,
                    detail: "Standalone local config valid (no Hub sync URL configured)".to_string(),
                });
            }
        }
        Err(e) => checks.push(DiagnosticCheck {
            name: "config_and_hub_sync".to_string(),
            status: CheckStatus::Fail,
            detail: format!("Invalid config.toml: {e}"),
        }),
    }

    // The settings file is written by the person, not by FailureMode, so it is never
    // changed here. When it holds the sync key and other accounts can read it, say so.
    if let Some(check) = config_permissions_check(config_path) {
        checks.push(check);
    }

    // 8. Binary info
    let exe = std::env::current_exe()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| "failuremode".to_string());
    checks.push(DiagnosticCheck {
        name: "binary".to_string(),
        status: CheckStatus::Pass,
        detail: format!("version={} path={exe}", env!("CARGO_PKG_VERSION")),
    });

    let mut report = DoctorReport::from_checks(checks);
    report.not_running = not_running;
    report
}

/// Says that a hub's alerts carry no link, and the two places a dashboard address is set.
/// Warns when another account on this computer can read FailureMode's data folder or its
/// database. `None` when there is nothing on disk yet.
/// Warns when the settings file holds this computer's sync key and another account on this
/// computer can read it. `None` when there is no file, no key in it, or nothing to warn about.
fn config_permissions_check(config_path: Option<&Path>) -> Option<DiagnosticCheck> {
    let path = config_path
        .map(PathBuf::from)
        .unwrap_or_else(FileConfig::default_path);
    let raw = std::fs::read_to_string(&path).ok()?;
    let holds_a_key = toml::from_str::<FileConfig>(&raw)
        .ok()
        .and_then(|cfg| cfg.enroll_token)
        .is_some_and(|key| !key.trim().is_empty());
    if !holds_a_key {
        return None;
    }
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty())?;
    let (_, mode) = find_loose_permissions(parent)
        .into_iter()
        .find(|(found, _)| *found == path)?;
    let shown_path = shown(&path);
    Some(DiagnosticCheck {
        name: "config_permissions".to_string(),
        status: CheckStatus::Warn,
        detail: format!(
            "{shown_path} holds this computer's sync key and other accounts on this computer can read it (mode {mode:o}). Make it private with: chmod 600 {shown_path}"
        ),
    })
}

fn data_permissions_check(data_dir: Option<&Path>, db_path: &str) -> Option<DiagnosticCheck> {
    let mut loose: Vec<(PathBuf, u32)> = Vec::new();
    let mut looked = false;
    if let Some(dir) = data_dir.filter(|dir| dir.is_dir()) {
        looked = true;
        loose.extend(find_loose_permissions(dir));
    }
    let db = Path::new(db_path);
    let db_inside = data_dir.is_some_and(|dir| db.starts_with(dir));
    if db_path != ":memory:" && !db_inside && db.is_file() {
        looked = true;
        for suffix in ["", "-wal", "-shm"] {
            let mut name = db.as_os_str().to_owned();
            name.push(suffix);
            let file = PathBuf::from(name);
            if let Some(parent) = file.parent().filter(|p| !p.as_os_str().is_empty()) {
                if let Some(found) = find_loose_permissions(parent)
                    .into_iter()
                    .find(|(path, _)| *path == file)
                {
                    loose.push(found);
                }
            }
        }
    }
    if !looked {
        return None;
    }
    let shown_dir = data_dir.map(shown).unwrap_or_else(|| shown(db));
    if loose.is_empty() {
        return Some(DiagnosticCheck {
            name: "data_permissions".to_string(),
            status: CheckStatus::Pass,
            detail: format!("Only your account can read {shown_dir} and the database"),
        });
    }
    let (example, mode) = &loose[0];
    let fix_target = if db_inside || !db.is_file() { shown_dir.clone() } else { shown(db) };
    Some(DiagnosticCheck {
        name: "data_permissions".to_string(),
        status: CheckStatus::Warn,
        detail: format!(
            "Other accounts on this computer can read {} of FailureMode's files and folders (for example {}, mode {:o}). They hold your agents' scrubbed runs. FailureMode makes them private each time it opens the database, so restarting it fixes this; to fix it now, run `chmod -R go-rwx {fix_target}`",
            loose.len(),
            shown(example),
            mode
        ),
    })
}

fn alert_links_check() -> DiagnosticCheck {
    DiagnosticCheck {
        name: "alert_links".to_string(),
        status: CheckStatus::Info,
        detail: "Alerts from this hub carry no link to the dashboard, because no dashboard address is set. Set it in the dashboard under Settings (Dashboard Base URL), or start the hub with `--dashboard-url https://your-hub-address`.".to_string(),
    }
}

/// Says how Claude Code is connected. There are two ways: `failuremode connect claude`
/// writes hooks into the settings file, and the FailureMode plugin for Claude Code brings
/// its own. One of them is right. Both at once records every run twice, and neither is not
/// a fault: FailureMode also takes runs from the SDKs, the wrappers and the proxy.
fn claude_connection_check(settings_path: &Path) -> DiagnosticCheck {
    let name = "claude_hooks".to_string();
    let shown = shown(settings_path);
    let binary = std::env::current_exe()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| "failuremode".to_string());

    let (hooks, will_not_run, plugin) = match (
        inspect_claude_hooks(settings_path, &binary, None),
        enabled_failuremode_plugin(settings_path),
    ) {
        (Ok(report), Ok(plugin)) => (report.failuremode_hooks(), report.why_not(), plugin),
        (Err(err), _) | (_, Err(err)) => {
            return DiagnosticCheck {
                name,
                status: CheckStatus::Warn,
                detail: format!(
                    "Cannot tell whether Claude Code is connected: {}",
                    one_line(&format!("{err:#}"))
                ),
            }
        }
    };
    let hooks_in_words = if hooks == 1 {
        "1 FailureMode hook".to_string()
    } else {
        format!("{hooks} FailureMode hooks")
    };

    // Hooks that are in the file and would not run are not a connection.
    if let Some(why) = will_not_run {
        let fix = match &plugin {
            Some(_) => "Claude Code is connected through the FailureMode plugin, so run `failuremode disconnect claude` to take these hooks out.",
            None => "Run `failuremode connect claude` to repair them. If the reason is `disableAllHooks`, take that setting out of the file yourself.",
        };
        return DiagnosticCheck {
            name,
            status: CheckStatus::Warn,
            detail: format!(
                "FailureMode's hooks are in {shown} but {}. {fix}",
                one_line(&why)
            ),
        };
    }

    match (hooks > 0, plugin) {
        (true, Some(plugin)) => DiagnosticCheck {
            name,
            status: CheckStatus::Warn,
            detail: format!(
                "Claude Code is connected twice, so every run is recorded twice: {hooks_in_words} in {shown}, and the FailureMode plugin ({plugin}) is turned on. Run `failuremode disconnect claude` to remove the hooks from the settings file and keep the plugin."
            ),
        },
        (true, None) => DiagnosticCheck {
            name,
            status: CheckStatus::Pass,
            detail: format!(
                "Claude Code is connected: {hooks_in_words} in {shown}. Do not also install the FailureMode plugin for Claude Code: using both records every run twice."
            ),
        },
        (false, Some(plugin)) => DiagnosticCheck {
            name,
            status: CheckStatus::Pass,
            detail: format!(
                "Claude Code is connected through the FailureMode plugin ({plugin} is turned on in {shown}). Do not also run `failuremode connect claude`: using both records every run twice."
            ),
        },
        (false, None) => DiagnosticCheck {
            name,
            status: CheckStatus::Info,
            detail: format!(
                "No FailureMode hooks or plugin found in {shown}. There are two ways to connect Claude Code: install the FailureMode plugin for Claude Code, or run `failuremode connect claude`. Use one, never both: using both records every run twice. A plugin turned on only inside one project does not show here."
            ),
        },
    }
}

/// Says whether capture is paused and how much was not recorded, and whether the running
/// companion agrees with the pause file.
fn capture_check(
    pause_file: &Path,
    companion: &CompanionProbe,
    now: DateTime<Utc>,
    times: TimeStyle,
) -> DiagnosticCheck {
    let name = "capture".to_string();
    let reading = pause::read_pause(pause_file, now);
    let disagreement = pause_disagreement(reading.is_paused(), companion);
    let not_recorded = pause::not_recorded_count(pause_file);

    let mut detail = match &reading {
        PauseReading::NotPaused => "Capture is on".to_string(),
        PauseReading::Paused(state) => {
            let mut text = match state.until {
                Some(until) => format!("Capture is paused until {}", format_time(until, times)),
                None => "Capture is paused until someone resumes it".to_string(),
            };
            text.push_str(&format!(" (paused {})", format_time(state.paused_at, times)));
            if let Some(reason) = state.reason.as_deref().map(one_line).filter(|r| !r.is_empty()) {
                text.push_str(&format!(". Reason: {reason}"));
            }
            text.push_str(&format!(
                ". {}. To record again, run `failuremode resume`",
                not_recorded_so_far(not_recorded)
            ));
            text
        }
        PauseReading::Unreadable(why) => format!(
            "Capture is paused, to be safe: the pause file cannot be read ({}). {}. Run `failuremode resume` to turn capture back on",
            one_line(why),
            not_recorded_so_far(not_recorded)
        ),
    };
    if let Some(disagreement) = &disagreement {
        detail.push_str(&format!(". Warning: {disagreement}"));
    }
    detail.push('.');

    DiagnosticCheck {
        name,
        status: if reading.is_paused() || disagreement.is_some() {
            CheckStatus::Warn
        } else {
            CheckStatus::Pass
        },
        detail,
    }
}

/// Whether the hub answers, and then whether it takes the sync key: one check that says
/// which of the two failed, with the next step. The key goes to the hub alone and is never
/// part of what is shown.
async fn hub_sync_check(
    client: &reqwest::Client,
    hub: &str,
    key: Option<&str>,
    key_from_flag: bool,
) -> DiagnosticCheck {
    use crate::lifecycle::HubKeyCheck;
    let hub = hub.trim().trim_end_matches('/');
    let check = |status, detail: String| DiagnosticCheck {
        name: "config_and_hub_sync".to_string(),
        status,
        detail,
    };
    let set_key = if key_from_flag {
        "give it with --sync-api-key (or FAILUREMODE_SYNC_API_KEY) where the companion is started"
    } else {
        "set it as `enroll_token` in config.toml"
    };
    match client.get(format!("{hub}/healthz")).send().await {
        Err(err) => {
            let why = if err.is_timeout() {
                "the hub did not answer in time"
            } else if err.is_connect() {
                "could not connect to the hub"
            } else {
                "the request to the hub could not be sent"
            };
            check(
                CheckStatus::Warn,
                format!(
                    "The hub at {hub} could not be reached ({why}), so the sync key was not checked. Runs wait on this computer and are sent when the hub answers. \
                     Next: check that the hub is running, that the address is right, and that this computer can reach it (for example on the company network or VPN)."
                ),
            )
        }
        Ok(response) if !response.status().is_success() => check(
            CheckStatus::Warn,
            format!(
                "Something answers at {hub}, but with HTTP {} instead of a hub's health report, so the sync key was not checked. \
                 Next: check that this is the hub's address.",
                response.status().as_u16()
            ),
        ),
        Ok(_) => match crate::lifecycle::check_hub_key(hub, key).await {
            HubKeyCheck::Accepted => check(
                CheckStatus::Pass,
                format!("Hub configured and reachable at {hub}, and it takes this computer's sync key."),
            ),
            HubKeyCheck::NoKey => check(
                CheckStatus::Warn,
                format!(
                    "The hub at {hub} answers, but it asks for a sync key and this computer has none, so its runs will not reach the hub. \
                     Next: ask the hub's admin for a sync key and {set_key}."
                ),
            ),
            HubKeyCheck::Rejected { http_status } => check(
                CheckStatus::Warn,
                format!(
                    "The hub at {hub} answers, but it turned down this computer's sync key (HTTP {http_status}), so its runs will not reach the hub. The key is wrong, revoked or for another hub. \
                     Next: ask the hub's admin for a new sync key and {set_key}."
                ),
            ),
            HubKeyCheck::NoSyncPermission => check(
                CheckStatus::Warn,
                format!(
                    "The hub at {hub} answers and knows this computer's key, but the key may not send runs, so they will not reach the hub. \
                     Next: ask the hub's admin for a key with the sync scope."
                ),
            ),
            HubKeyCheck::Unknown { why } => check(
                CheckStatus::Warn,
                format!(
                    "The hub at {hub} answers, but whether it takes this computer's sync key could not be checked: {why}."
                ),
            ),
        },
    }
}

/// Turns the problems a running server lists in `/healthz` into one doctor check.
///
/// "No problems" is said only when the list was read and is empty, and the count the server
/// gives agrees with it. A list this version cannot read, or a count that disagrees with the
/// list, is a warning that says the problems could not be read.
fn system_problems_check(health: &serde_json::Value, times: TimeStyle) -> DiagnosticCheck {
    let name = "system_problems".to_string();
    let Some(active_json) = health.get("system_problems") else {
        return DiagnosticCheck {
            name,
            status: CheckStatus::Warn,
            detail: "The running server is an older version that does not report its own problems. Restart it to pick up this version.".to_string(),
        };
    };
    let could_not_read = |why: String| DiagnosticCheck {
        name: "system_problems".to_string(),
        status: CheckStatus::Warn,
        detail: format!(
            "Could not read the problems FailureMode reports about itself: {why}. That is not the same as having none. Open the dashboard to see them, or restart FailureMode so that it and this command are the same version."
        ),
    };

    let active: Vec<SystemProblem> = match serde_json::from_value(active_json.clone()) {
        Ok(active) => active,
        Err(err) => {
            return could_not_read(format!(
                "the list is not in a form this version understands ({})",
                one_line(&err.to_string())
            ))
        }
    };
    let resolved: Vec<SystemProblem> = match health.get("system_problems_recently_resolved") {
        None | Some(serde_json::Value::Null) => Vec::new(),
        Some(resolved_json) => match serde_json::from_value(resolved_json.clone()) {
            Ok(resolved) => resolved,
            Err(err) => {
                return could_not_read(format!(
                    "the list of recently resolved problems is not in a form this version understands ({})",
                    one_line(&err.to_string())
                ))
            }
        },
    };
    // The server gives the count beside the list. If the two disagree, the list is not
    // the whole story, and an empty list must not be read as "none".
    if let Some(count) = health.get("system_problem_count") {
        match count.as_u64() {
            Some(count) if count == active.len() as u64 => {}
            Some(count) => {
                return could_not_read(format!(
                    "it says it has {count}, but lists {}",
                    active.len()
                ))
            }
            None => return could_not_read("the count it gives is not a number".to_string()),
        }
    }

    let mut lines = Vec::new();
    for problem in &active {
        let mut line = format!(
            "- {} ({} since {})",
            problem.message.trim_end_matches('.'),
            problem.count,
            format_time(problem.first_seen, times),
        );
        if !problem.detail.is_empty() {
            line.push_str(&format!(". Last error: {}", problem.detail));
        }
        line.push_str(&format!(". Next step: {}", problem.next_step));
        lines.push(line);
    }
    for problem in &resolved {
        lines.push(format!(
            "- Resolved {}: {} ({} between {} and {})",
            problem
                .resolved_at
                .map(|at| format_time(at, times))
                .unwrap_or_default(),
            problem.message.trim_end_matches('.'),
            problem.count,
            format_time(problem.first_seen, times),
            format_time(problem.last_seen, times),
        ));
    }

    let headline = match (active.len(), resolved.len()) {
        (0, 0) => "FailureMode reports no problems of its own".to_string(),
        (0, n) => format!("No problem right now; {n} resolved in the last 24 hours"),
        (1, _) => "FailureMode has 1 problem".to_string(),
        (n, _) => format!("FailureMode has {n} problems"),
    };
    let detail = if lines.is_empty() {
        headline
    } else {
        format!("{headline}\n         {}", lines.join("\n         "))
    };

    DiagnosticCheck {
        name,
        status: if active.is_empty() {
            CheckStatus::Pass
        } else {
            CheckStatus::Warn
        },
        detail,
    }
}

/// A run given up on this recently is still worth a warning.
const DROPPED_STAYS_A_WARNING_FOR_DAYS: i64 = 7;

/// Reports runs that have not reached FailureMode. The hook, the wrappers and the proxy
/// fail open so they cannot break the agent they watch; this is where what they could not
/// deliver is shown. Runs that are waiting are kept and sent again. Runs that were given up
/// on are gone, and are counted here with the reason.
///
/// Reads the delivery record as the hook writes it: with nothing waiting,
/// `first_undelivered_at`, `last_undelivered_at` and `last_error` are `null`, and
/// `dropped_count`, `last_dropped_at` and `last_dropped_reason` appear once a run has been
/// given up on. No record at all means nothing was ever sent this way, and no check.
fn hook_delivery_check(
    paths: &HookPaths,
    now: DateTime<Utc>,
    times: TimeStyle,
    start_command: &str,
) -> Option<DiagnosticCheck> {
    let format_time = |at: DateTime<Utc>| format_time(at, times);
    let name = "hook_delivery".to_string();
    let status = match read_hook_status(&paths.status_file) {
        Ok(None) => return None,
        Ok(Some(status)) => status,
        Err(err) => {
            return Some(DiagnosticCheck {
                name,
                status: CheckStatus::Warn,
                detail: format!(
                    "The delivery record cannot be read, so FailureMode cannot say whether runs are waiting: {}.",
                    one_line(&format!("{err:#}"))
                ),
            })
        }
    };
    let last_delivered = status
        .last_delivered_at
        .map(format_time)
        .unwrap_or_else(|| "never".to_string());
    let runs = |count: u64, one: &str, many: &str| {
        if count == 1 {
            format!("1 run {one}")
        } else {
            format!("{count} runs {many}")
        }
    };

    let dropped = (status.dropped_count > 0).then(|| {
        let mut text = format!(
            "{} given up on and will not be sent",
            runs(status.dropped_count, "was", "were")
        );
        if let Some(at) = status.last_dropped_at {
            text.push_str(&format!(", most recently {}", format_time(at)));
        }
        if let Some(reason) = status
            .last_dropped_reason
            .as_deref()
            .map(one_line)
            .filter(|r| !r.is_empty())
        {
            text.push_str(&format!(": {reason}"));
        }
        text.push('.');
        text
    });
    let dropped_recently = status.dropped_count > 0
        && status
            .last_dropped_at
            .is_none_or(|at| at >= now - chrono::Duration::days(DROPPED_STAYS_A_WARNING_FOR_DAYS));

    if status.undelivered_count == 0 {
        let mut detail = format!("No runs are waiting to be sent (last delivered: {last_delivered}).");
        if let Some(dropped) = &dropped {
            detail.push_str(&format!(" {dropped}"));
        }
        return Some(DiagnosticCheck {
            name,
            status: if dropped_recently {
                CheckStatus::Warn
            } else {
                CheckStatus::Pass
            },
            detail,
        });
    }

    let window = match (status.first_undelivered_at, status.last_undelivered_at) {
        (Some(first), Some(last)) if format_time(first) != format_time(last) => {
            format!(", from {} to {}", format_time(first), format_time(last))
        }
        (Some(at), _) | (None, Some(at)) => format!(", since {}", format_time(at)),
        (None, None) => String::new(),
    };
    let error = status
        .last_error
        .as_deref()
        .map(one_line)
        .filter(|e| !e.is_empty())
        .map(|e| format!(" Last error: {e}."))
        .unwrap_or_default();
    let dropped = dropped.map(|d| format!(" {d}")).unwrap_or_default();

    Some(DiagnosticCheck {
        name,
        status: CheckStatus::Warn,
        detail: format!(
            "{} waiting to be sent to FailureMode{window}.{error} {} kept in {} and recorded when the companion starts, or sent again when the next run gets through. Last delivered: {last_delivered}.{dropped} Make sure FailureMode is running (`{start_command}`).",
            runs(status.undelivered_count, "is", "are"),
            if status.undelivered_count == 1 { "It is" } else { "They are" },
            shown(&paths.undelivered_dir),
        ),
    })
}

fn format_time(at: DateTime<Utc>, times: TimeStyle) -> String {
    match times {
        TimeStyle::Local => crate::lifecycle::local_time(at),
        TimeStyle::Utc => at.format("%Y-%m-%d %H:%M UTC").to_string(),
    }
}

/// One short line of text taken from a file, safe to print in a terminal.
fn one_line(text: &str) -> String {
    let cleaned: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let joined = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = joined.chars();
    let head: String = chars.by_ref().take(160).collect();
    if chars.next().is_some() {
        format!("{head}...")
    } else {
        head
    }
}

fn run_redaction_self_test() -> DiagnosticCheck {
    let synthetic_key = "0x4c0883a69102937d6231471b5dbb6204fe5129617082792ae468d01a3f362318";
    let synthetic_seed =
        "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
    let public_wallet = "0x742d35Cc6634C0532925a3b844Bc454e4438f44e";

    let mut run = UnredactedRun::new(RunIdentity::local("doctor", "doctor", "self-test"));
    run.final_output = json!({
        "wallet": public_wallet,
        "private_key": synthetic_key,
        "mnemonic": synthetic_seed,
    });

    let redactor = Redactor::with_stage("doctor_self_test");
    let scrubbed = redactor.scrub(run);
    let dumped = serde_json::to_string(&scrubbed).unwrap_or_default();

    let leaked_key = dumped.contains(synthetic_key);
    let leaked_seed = dumped.contains(synthetic_seed);
    let kept_wallet = dumped.contains(public_wallet);

    if !leaked_key && !leaked_seed && kept_wallet && scrubbed.redaction_summary.secrets_scrubbed >= 2
    {
        DiagnosticCheck {
            name: "redaction_self_test".to_string(),
            status: CheckStatus::Pass,
            detail: format!(
                "Scrubbed {} synthetic secrets (EVM key + BIP-39 mnemonic) while preserving public wallet address",
                scrubbed.redaction_summary.secrets_scrubbed
            ),
        }
    } else {
        DiagnosticCheck {
            name: "redaction_self_test".to_string(),
            status: CheckStatus::Fail,
            detail: format!(
                "Self-test failed: leaked_key={leaked_key}, leaked_seed={leaked_seed}, kept_wallet={kept_wallet}"
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn scratch_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("fm-doctor-{name}-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).expect("scratch dir");
        dir
    }

    #[cfg(unix)]
    #[test]
    fn data_readable_by_other_accounts_is_a_warning_with_the_fix() {
        use std::os::unix::fs::PermissionsExt;
        let root = scratch_dir("perms");
        let data = root.join(".failuremode");
        fs::create_dir_all(&data).unwrap();
        let db = data.join("state.db");
        fs::write(&db, "").unwrap();
        fs::set_permissions(&data, fs::Permissions::from_mode(0o700)).unwrap();
        fs::set_permissions(&db, fs::Permissions::from_mode(0o600)).unwrap();
        let private = data_permissions_check(Some(&data), db.to_str().unwrap()).expect("a check");
        assert_eq!(private.status, CheckStatus::Pass);

        fs::set_permissions(&db, fs::Permissions::from_mode(0o644)).unwrap();
        let loose = data_permissions_check(Some(&data), db.to_str().unwrap()).expect("a check");
        let _ = fs::remove_dir_all(&root);
        assert_eq!(loose.status, CheckStatus::Warn);
        assert!(loose.detail.contains("mode 644"), "{}", loose.detail);
        assert!(loose.detail.contains("chmod -R go-rwx"), "{}", loose.detail);

        // Nothing on disk yet: no check at all.
        assert!(data_permissions_check(Some(&root.join("missing")), "/nonexistent/state.db").is_none());
    }

    #[cfg(unix)]
    #[test]
    fn a_settings_file_with_a_sync_key_that_others_can_read_is_a_warning_with_the_fix() {
        use std::os::unix::fs::PermissionsExt;
        let root = scratch_dir("config-perms");
        let config = root.join("config.toml");

        // No sync key in the file: nothing to say, whoever can read it.
        fs::write(&config, "hub_url = \"https://hub.example.com\"\n").unwrap();
        fs::set_permissions(&config, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(config_permissions_check(Some(&config)).is_none());

        fs::write(
            &config,
            "hub_url = \"https://hub.example.com\"\nenroll_token = \"fm_enroll_example\"\n",
        )
        .unwrap();
        fs::set_permissions(&config, fs::Permissions::from_mode(0o644)).unwrap();
        let loose = config_permissions_check(Some(&config)).expect("a warning");
        assert_eq!(loose.status, CheckStatus::Warn);
        assert!(loose.detail.contains("mode 644"), "{}", loose.detail);
        assert!(loose.detail.contains("chmod 600"), "{}", loose.detail);
        assert!(!loose.detail.contains("fm_enroll_example"), "the warning repeats the key");

        fs::set_permissions(&config, fs::Permissions::from_mode(0o600)).unwrap();
        let private = config_permissions_check(Some(&config));
        let _ = fs::remove_dir_all(&root);
        assert!(private.is_none());
    }

    /// A data folder holding the delivery record exactly as given.
    fn with_status(contents: &str) -> (PathBuf, HookPaths) {
        let dir = scratch_dir("delivery");
        let paths = HookPaths::under(&dir);
        fs::write(&paths.status_file, contents).expect("write hook status");
        (dir, paths)
    }

    fn at(text: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(text).unwrap().with_timezone(&Utc)
    }

    fn check(name: &str, status: CheckStatus) -> DiagnosticCheck {
        DiagnosticCheck {
            name: name.to_string(),
            status,
            detail: String::new(),
        }
    }

    #[test]
    fn the_overall_line_never_says_healthy_over_a_warning() {
        let healthy = DoctorReport::from_checks(vec![
            check("daemon_liveness", CheckStatus::Pass),
            // An optional part that is not set up is not a problem.
            check("claude_hooks", CheckStatus::Info),
        ]);
        assert!(healthy.healthy);
        assert_eq!(healthy.overall, Overall::Healthy);
        assert!(!healthy.has_failures());
        assert_eq!(healthy.overall_line(), "Overall status: HEALTHY");

        let warned = DoctorReport::from_checks(vec![
            check("daemon_liveness", CheckStatus::Pass),
            check("system_problems", CheckStatus::Warn),
            check("capture", CheckStatus::Warn),
        ]);
        assert!(!warned.healthy);
        assert_eq!(warned.overall, Overall::NeedsAttention);
        // A warning does not change the exit code.
        assert!(!warned.has_failures());
        assert_eq!(
            warned.overall_line(),
            "Overall status: NEEDS ATTENTION: 2 checks need a look (system_problems, capture). See the lines marked [WARN]."
        );
        assert!(!warned.overall_line().contains("HEALTHY"));

        let one_warning = DoctorReport::from_checks(vec![check("hook_delivery", CheckStatus::Warn)]);
        assert_eq!(
            one_warning.overall_line(),
            "Overall status: NEEDS ATTENTION: 1 check needs a look (hook_delivery). See the lines marked [WARN]."
        );

        let failed = DoctorReport::from_checks(vec![
            check("sqlite_and_audit_chain", CheckStatus::Fail),
            check("capture", CheckStatus::Warn),
        ]);
        assert!(!failed.healthy);
        assert!(failed.has_failures());
        assert_eq!(failed.overall, Overall::IssuesDetected);
        assert_eq!(
            failed.overall_line(),
            "Overall status: ISSUES DETECTED: 1 check failed (sqlite_and_audit_chain), and 1 needs a look (capture). See the lines marked [FAIL] and [WARN]."
        );

        let json = serde_json::to_value(&warned).unwrap();
        assert_eq!(json["healthy"], false);
        assert_eq!(json["overall"], "needs_attention");
        assert_eq!(json["warnings"], json!(["system_problems", "capture"]));
    }

    #[test]
    fn waiting_runs_are_reported() {
        let (dir, paths) = with_status(
            r#"{"undelivered_count": 3, "first_undelivered_at": "2026-12-01T14:02:00Z",
                "last_undelivered_at": "2026-12-01T14:09:30Z", "last_error": "connection refused",
                "last_delivered_at": null}"#,
        );
        let check = hook_delivery_check(&paths, at("2026-12-01T15:00:00Z"), TimeStyle::Utc, "failuremode local").expect("a check");
        let _ = fs::remove_dir_all(&dir);

        assert_eq!(check.name, "hook_delivery");
        assert_eq!(check.status, CheckStatus::Warn);
        assert!(check
            .detail
            .starts_with("3 runs are waiting to be sent to FailureMode, from 2026-12-01 14:02 UTC to 2026-12-01 14:09 UTC."));
        assert!(check.detail.contains("Last error: connection refused."));
        assert!(check.detail.contains("They are kept in "));
        assert!(check.detail.contains("recorded when the companion starts, or sent again when the next run gets through"));
        assert!(check.detail.contains("Last delivered: never."));
    }

    #[test]
    fn the_record_the_hook_really_writes_is_accepted() {
        // Nothing waiting: the three "undelivered" keys are null and no "dropped" key exists.
        let (dir, paths) = with_status(
            r#"{
  "undelivered_count": 0,
  "first_undelivered_at": null,
  "last_undelivered_at": null,
  "last_error": null,
  "last_delivered_at": "2026-12-01T15:00:00Z"
}
"#,
        );
        let check = hook_delivery_check(&paths, at("2026-12-01T15:05:00Z"), TimeStyle::Utc, "failuremode local").expect("a check");
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(check.status, CheckStatus::Pass);
        assert_eq!(
            check.detail,
            "No runs are waiting to be sent (last delivered: 2026-12-01 15:00 UTC)."
        );
    }

    #[test]
    fn runs_given_up_on_are_shown() {
        // After a run is given up on, three more keys appear.
        let record = r#"{
  "undelivered_count": 0,
  "first_undelivered_at": null,
  "last_undelivered_at": null,
  "last_error": null,
  "last_delivered_at": "2026-12-01T15:00:00Z",
  "dropped_count": 2,
  "last_dropped_at": "2026-12-01T14:30:00Z",
  "last_dropped_reason": "the server answered HTTP 422 and will not take the run"
}
"#;
        let (dir, paths) = with_status(record);
        let recent = hook_delivery_check(&paths, at("2026-12-02T09:00:00Z"), TimeStyle::Utc, "failuremode local").expect("a check");
        let long_ago = hook_delivery_check(&paths, at("2026-12-20T09:00:00Z"), TimeStyle::Utc, "failuremode local").expect("a check");
        let _ = fs::remove_dir_all(&dir);

        assert_eq!(recent.status, CheckStatus::Warn);
        assert_eq!(
            recent.detail,
            "No runs are waiting to be sent (last delivered: 2026-12-01 15:00 UTC). 2 runs were given up on and will not be sent, most recently 2026-12-01 14:30 UTC: the server answered HTTP 422 and will not take the run."
        );
        // An old loss is still shown, but no longer asks for attention.
        assert_eq!(long_ago.status, CheckStatus::Pass);
        assert!(long_ago.detail.contains("2 runs were given up on"));

        // Waiting and given up on at the same time: both are said.
        let (dir, paths) = with_status(
            r#"{"undelivered_count": 1, "first_undelivered_at": "2026-12-01T14:02:00Z",
                "last_undelivered_at": "2026-12-01T14:02:00Z", "last_error": "timed out",
                "last_delivered_at": "2026-12-01T13:00:00Z", "dropped_count": 1,
                "last_dropped_at": "2026-12-01T14:01:00Z",
                "last_dropped_reason": "the run was larger than 5 MB, too large to keep for later"}"#,
        );
        let both = hook_delivery_check(&paths, at("2026-12-01T15:00:00Z"), TimeStyle::Utc, "failuremode local").expect("a check");
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(both.status, CheckStatus::Warn);
        assert!(both.detail.starts_with(
            "1 run is waiting to be sent to FailureMode, since 2026-12-01 14:02 UTC. Last error: timed out. It is kept in "
        ));
        assert!(both.detail.contains(
            "1 run was given up on and will not be sent, most recently 2026-12-01 14:01 UTC: the run was larger than 5 MB"
        ));
    }

    #[test]
    fn no_record_is_no_check_and_a_broken_record_is_a_warning() {
        let dir = scratch_dir("none");
        assert!(hook_delivery_check(&HookPaths::under(&dir), Utc::now(), TimeStyle::Utc, "failuremode local").is_none());
        let _ = fs::remove_dir_all(&dir);

        let (dir, paths) = with_status("not json at all");
        let check = hook_delivery_check(&paths, Utc::now(), TimeStyle::Utc, "failuremode local").expect("a check");
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(check.status, CheckStatus::Warn);
        assert!(check.detail.starts_with("The delivery record cannot be read"));
    }

    #[test]
    fn hook_error_text_is_printed_on_one_short_line() {
        let long_error = format!("first line\nsecond line \u{1b}[31m {}", "x".repeat(400));
        let (dir, paths) = with_status(
            &json!({
                "undelivered_count": 1,
                "first_undelivered_at": "2026-12-01T14:02:00Z",
                "last_undelivered_at": "2026-12-01T14:02:00Z",
                "last_error": long_error,
                "last_delivered_at": "2026-12-01T13:00:00Z",
            })
            .to_string(),
        );
        let check = hook_delivery_check(&paths, at("2026-12-01T15:00:00Z"), TimeStyle::Utc, "failuremode local").expect("a check");
        let _ = fs::remove_dir_all(&dir);

        assert!(check.detail.starts_with("1 run is waiting to be sent"));
        assert!(check.detail.contains(", since 2026-12-01 14:02 UTC"));
        assert!(!check.detail.contains('\n'));
        assert!(!check.detail.contains('\u{1b}'));
        assert!(check.detail.contains("first line second line"));
        assert!(check.detail.len() < 900);
    }

    /// A Claude settings file in a scratch folder. Never the real one.
    fn claude_settings(contents: &str) -> (PathBuf, PathBuf) {
        let dir = scratch_dir("claude");
        let path = dir.join("settings.json");
        fs::write(&path, contents).expect("write settings");
        (dir, path)
    }

    /// The three hooks `failuremode connect claude` writes, for a program that exists and can
    /// be run: this test program itself, which is what the check takes for `failuremode`.
    fn connect_hooks(events: &[&str]) -> String {
        let program = std::env::current_exe().expect("current_exe").display().to_string();
        let entries: Vec<String> = events
            .iter()
            .map(|event| {
                let flag = match *event {
                    "PostToolUse" => "post-tool-use",
                    "PostToolUseFailure" => "post-tool-use-failure",
                    _ => "stop",
                };
                let command = fm_capture::claude_settings::hook_command(&program, flag, "http://127.0.0.1:4318");
                format!(
                    "{}: [{{\"matcher\": \"*\", \"hooks\": [{{\"type\": \"command\", \"command\": {}}}]}}]",
                    serde_json::to_string(event).unwrap(),
                    serde_json::to_string(&command).unwrap()
                )
            })
            .collect();
        format!("\"hooks\": {{ {} }}", entries.join(", "))
    }

    const ALL_THREE: [&str; 3] = ["PostToolUse", "PostToolUseFailure", "Stop"];

    #[test]
    fn claude_code_connected_by_hooks_or_by_the_plugin_passes() {
        let (dir, path) = claude_settings(&format!("{{ {} }}", connect_hooks(&ALL_THREE)));
        let hooks = claude_connection_check(&path);
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(hooks.status, CheckStatus::Pass, "{}", hooks.detail);
        assert!(hooks.detail.starts_with("Claude Code is connected: 3 FailureMode hooks in "));
        assert!(!hooks.detail.contains("failuremode connect claude"));

        let (dir, path) = claude_settings(r#"{"enabledPlugins": {"failuremode@failuremode": true}}"#);
        let plugin = claude_connection_check(&path);
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(plugin.status, CheckStatus::Pass);
        assert!(plugin.detail.starts_with(
            "Claude Code is connected through the FailureMode plugin (failuremode@failuremode is turned on in "
        ));
        // A plugin user is told not to run the command that would record everything twice.
        assert!(plugin.detail.contains("Do not also run `failuremode connect claude`"));
    }

    #[test]
    fn hooks_that_would_not_do_their_job_are_a_warning_and_never_called_connected() {
        // One of the three is missing.
        let (dir, path) = claude_settings(&format!("{{ {} }}", connect_hooks(&ALL_THREE[..2])));
        let check = claude_connection_check(&path);
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(check.status, CheckStatus::Warn);
        assert!(check.detail.starts_with("FailureMode's hooks are in "), "{}", check.detail);
        assert!(check.detail.contains(" but are not complete: there is no FailureMode hook for Stop. Run `failuremode connect claude` to repair them."), "{}", check.detail);
        assert!(!check.detail.contains("is connected"));

        // The program the hooks name is gone.
        let (dir, path) = claude_settings(
            r#"{"hooks": {"Stop": [{"matcher": "*", "hooks": [{"type": "command",
                "command": "/nowhere/at/all/failuremode hook --event stop --server http://127.0.0.1:4318"}]}]}}"#,
        );
        let check = claude_connection_check(&path);
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(check.status, CheckStatus::Warn);
        assert!(check.detail.contains(" but will not run: the program /nowhere/at/all/failuremode is not there."), "{}", check.detail);

        // Hooks are switched off altogether.
        let (dir, path) = claude_settings(&format!(
            "{{ \"disableAllHooks\": true, {} }}",
            connect_hooks(&ALL_THREE)
        ));
        let check = claude_connection_check(&path);
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(check.status, CheckStatus::Warn);
        assert!(check.detail.contains("will not run: Claude Code is told to run no hooks at all"), "{}", check.detail);
    }

    #[test]
    fn claude_code_connected_both_ways_is_a_warning_that_names_the_fix() {
        let (dir, path) = claude_settings(&format!(
            r#"{{ {}, "enabledPlugins": {{"failuremode@failuremode": true}} }}"#,
            connect_hooks(&ALL_THREE)
        ));
        let check = claude_connection_check(&path);
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(check.status, CheckStatus::Warn);
        assert!(check.detail.contains("connected twice, so every run is recorded twice"));
        assert!(check.detail.contains("Run `failuremode disconnect claude`"));
    }

    #[test]
    fn claude_code_not_connected_names_both_ways_and_is_not_a_warning() {
        for contents in [
            "{}",
            // Turned off, or another plugin entirely, is not the FailureMode plugin turned on.
            r#"{"enabledPlugins": {"failuremode@failuremode": false, "formatter@tools": true}}"#,
        ] {
            let (dir, path) = claude_settings(contents);
            let check = claude_connection_check(&path);
            let _ = fs::remove_dir_all(&dir);
            assert_eq!(check.status, CheckStatus::Info, "{contents}");
            assert!(check.detail.contains("install the FailureMode plugin for Claude Code"));
            assert!(check.detail.contains("or run `failuremode connect claude`"));
            assert!(check.detail.contains("using both records every run twice"));
        }

        let missing = scratch_dir("claude-missing").join("settings.json");
        assert_eq!(claude_connection_check(&missing).status, CheckStatus::Info);

        let (dir, path) = claude_settings("{ not json");
        let broken = claude_connection_check(&path);
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(broken.status, CheckStatus::Warn);
        assert!(broken.detail.starts_with("Cannot tell whether Claude Code is connected"));
    }

    fn companion(mode: &str, capture_paused: Option<bool>) -> CompanionProbe {
        CompanionProbe {
            url: "http://127.0.0.1:4471".to_string(),
            answers: true,
            running: true,
            version: Some(env!("CARGO_PKG_VERSION").to_string()),
            mode: Some(mode.to_string()),
            capture_paused,
            sync_enabled: None,
            problems: Vec::new(),
            pid: None,
        }
    }

    #[test]
    fn the_capture_check_shows_a_pause_and_what_it_did_not_record() {
        let dir = scratch_dir("capture");
        let pause_file = pause::pause_file_in(&dir);
        let now = at("2026-12-01T15:00:00Z");

        let on = capture_check(&pause_file, &companion("local", Some(false)), now, TimeStyle::Utc);
        assert_eq!(on.status, CheckStatus::Pass);
        assert_eq!(on.detail, "Capture is on.");

        pause::write_pause(
            &pause_file,
            &pause::PauseState {
                paused_at: at("2026-12-01T14:00:00Z"),
                until: Some(at("2026-12-01T16:00:00Z")),
                reason: Some("customer demo".to_string()),
            },
        )
        .unwrap();
        pause::note_not_recorded(&pause_file, 3);

        let paused = capture_check(&pause_file, &companion("local", Some(true)), now, TimeStyle::Utc);
        assert_eq!(paused.status, CheckStatus::Warn);
        assert_eq!(
            paused.detail,
            "Capture is paused until 2026-12-01 16:00 UTC (paused 2026-12-01 14:00 UTC). Reason: customer demo. 3 runs arrived and were not recorded. To record again, run `failuremode resume`."
        );

        // The companion must agree with the file. If it does not, the pause is not real.
        let disagrees = capture_check(&pause_file, &companion("local", Some(false)), now, TimeStyle::Utc);
        assert_eq!(disagrees.status, CheckStatus::Warn);
        assert!(disagrees.detail.contains(
            "Warning: the companion at http://127.0.0.1:4471 is still recording"
        ));
        let old = capture_check(&pause_file, &companion("local", None), now, TimeStyle::Utc);
        assert!(old.detail.contains("is an older version that keeps recording"));

        // A hub has no pause switch, so it is never asked to agree.
        let hub = capture_check(&pause_file, &companion("server", Some(false)), now, TimeStyle::Utc);
        assert!(!hub.detail.contains("Warning"));

        // After the end time the pause is over without anyone doing anything.
        let later = capture_check(&pause_file, &companion("local", Some(false)), at("2026-12-01T16:00:01Z"), TimeStyle::Utc);
        assert_eq!(later.status, CheckStatus::Pass);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn server_problems_are_printed_with_their_next_step() {
        let health = json!({
            "status": "ok",
            "system_problem_count": 1,
            "system_problems": [{
                "code": "alert_slack_engineering",
                "message": "Slack alerts to the engineering channel are failing.",
                "next_step": "Check the engineering channel webhook in Settings, then press Send Test Alert.",
                "first_seen": "2026-12-01T14:02:00Z",
                "last_seen": "2026-12-01T14:20:00Z",
                "count": 3,
                "detail": "HTTP 404"
            }],
            "system_problems_recently_resolved": [{
                "code": "hub_sync",
                "message": "Runs are not reaching the hub.",
                "next_step": "Check the hub address.",
                "first_seen": "2026-12-01T10:00:00Z",
                "last_seen": "2026-12-01T10:30:00Z",
                "count": 12,
                "resolved_at": "2026-12-01T10:31:00Z"
            }]
        });
        let check = system_problems_check(&health, TimeStyle::Utc);
        assert_eq!(check.name, "system_problems");
        assert_eq!(check.status, CheckStatus::Warn);
        assert!(check.detail.starts_with("FailureMode has 1 problem"));
        assert!(check.detail.contains(
            "Slack alerts to the engineering channel are failing (3 since 2026-12-01 14:02 UTC). Last error: HTTP 404. Next step: Check the engineering channel webhook"
        ));
        assert!(check
            .detail
            .contains("Resolved 2026-12-01 10:31 UTC: Runs are not reaching the hub (12 between"));

        let quiet = system_problems_check(&json!({ "system_problems": [] }), TimeStyle::Utc);
        assert_eq!(quiet.status, CheckStatus::Pass);
        assert_eq!(quiet.detail, "FailureMode reports no problems of its own");

        let old_server = system_problems_check(&json!({ "status": "ok" }), TimeStyle::Utc);
        assert_eq!(old_server.status, CheckStatus::Warn);
        assert!(old_server.detail.contains("older version"));
    }

    #[test]
    fn problems_that_cannot_be_read_are_never_reported_as_none() {
        // The list is there, but not in a form this version can read.
        for unreadable in [
            json!({ "system_problem_count": 1, "system_problems": "one problem" }),
            json!({ "system_problem_count": 1, "system_problems": [{ "what": "alerts are failing" }] }),
            json!({ "system_problems": [], "system_problems_recently_resolved": [{ "what": "x" }] }),
        ] {
            let check = system_problems_check(&unreadable, TimeStyle::Utc);
            assert_eq!(check.status, CheckStatus::Warn, "{unreadable}");
            assert!(
                check.detail.starts_with("Could not read the problems FailureMode reports about itself"),
                "{}",
                check.detail
            );
            assert!(check.detail.contains("That is not the same as having none"));
            assert!(!check.detail.contains("no problems of its own"), "{}", check.detail);
            assert!(!check.detail.contains('\n'));
        }

        // The count and the list disagree: an empty list is not the whole story.
        let disagrees = system_problems_check(
            &json!({ "system_problem_count": 2, "system_problems": [] }),
            TimeStyle::Utc,
        );
        assert_eq!(disagrees.status, CheckStatus::Warn);
        assert!(disagrees.detail.contains("it says it has 2, but lists 0"), "{}", disagrees.detail);
        assert!(!disagrees.detail.contains("no problems of its own"));

        let not_a_number = system_problems_check(
            &json!({ "system_problem_count": "none", "system_problems": [] }),
            TimeStyle::Utc,
        );
        assert_eq!(not_a_number.status, CheckStatus::Warn);

        // Read, empty, and the count agrees: only then is "no problems" said.
        let none = system_problems_check(
            &json!({ "system_problem_count": 0, "system_problems": [], "system_problems_recently_resolved": [] }),
            TimeStyle::Utc,
        );
        assert_eq!(none.status, CheckStatus::Pass);
        assert_eq!(none.detail, "FailureMode reports no problems of its own");
    }

    #[test]
    fn a_person_reads_times_on_their_own_clock_as_status_writes_them() {
        let moment = at("2026-12-01T14:02:00Z");
        let on_this_clock = crate::lifecycle::local_time(moment);
        assert_eq!(format_time(moment, TimeStyle::Local), on_this_clock);
        assert_eq!(format_time(moment, TimeStyle::Utc), "2026-12-01 14:02 UTC");

        let (dir, paths) = with_status(
            r#"{"undelivered_count": 1, "first_undelivered_at": "2026-12-01T14:02:00Z",
                "last_undelivered_at": "2026-12-01T14:02:00Z", "last_error": "timed out",
                "last_delivered_at": "2026-12-01T14:02:00Z"}"#,
        );
        let check = hook_delivery_check(&paths, at("2026-12-01T15:00:00Z"), TimeStyle::Local, "failuremode start")
            .expect("a check");
        let _ = fs::remove_dir_all(&dir);
        assert!(check.detail.contains(&format!(", since {on_this_clock}.")), "{}", check.detail);
        assert!(check.detail.contains(&format!("Last delivered: {on_this_clock}.")), "{}", check.detail);
        assert!(!check.detail.contains("UTC"), "{}", check.detail);
        // With a background service installed, the command named is the one that starts it.
        assert!(check.detail.ends_with("Make sure FailureMode is running (`failuremode start`)."));

        let health = json!({
            "system_problem_count": 1,
            "system_problems": [{
                "code": "hub_sync", "message": "Runs are not reaching the hub.",
                "next_step": "Check the hub address.", "first_seen": "2026-12-01T14:02:00Z",
                "last_seen": "2026-12-01T14:02:00Z", "count": 3
            }]
        });
        let problems = system_problems_check(&health, TimeStyle::Local);
        assert!(problems.detail.contains(&format!("(3 since {on_this_clock})")), "{}", problems.detail);
        assert!(!problems.detail.contains("UTC"));

        let dir = scratch_dir("capture-local");
        let pause_file = pause::pause_file_in(&dir);
        pause::write_pause(
            &pause_file,
            &pause::PauseState { paused_at: moment, until: Some(at("2026-12-01T16:00:00Z")), reason: None },
        )
        .unwrap();
        let paused = capture_check(&pause_file, &companion("local", Some(true)), moment, TimeStyle::Local);
        let _ = fs::remove_dir_all(&dir);
        assert!(paused.detail.contains(&format!("(paused {on_this_clock})")), "{}", paused.detail);
        assert!(!paused.detail.contains("UTC"));
    }

    /// An address nothing listens on: a port that was free a moment ago.
    async fn nothing_listens_here() -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        drop(listener);
        address
    }

    /// Something that answers `/healthz` with this body.
    async fn answering(body: serde_json::Value) -> (String, tokio::task::JoinHandle<()>) {
        let app = axum::Router::new().route(
            "/healthz",
            axum::routing::get(move || {
                let body = body.clone();
                async move { axum::Json(body) }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let serving = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (address, serving)
    }

    async fn doctor_at(address: &str, scratch: &Path, service_file: Option<&Path>) -> DoctorReport {
        run_doctor_with(DoctorInputs {
            server_url: address,
            db_path: ":memory:",
            claude_settings_path: &scratch.join("claude-settings.json"),
            config_path: Some(&scratch.join("config.toml")),
            max_db_mb: 500,
            data_dir: Some(&scratch.join("data")),
            service_file,
            times: TimeStyle::Local,
            sync_to: None,
            sync_key: None,
        })
        .await
    }

    #[tokio::test]
    async fn with_nothing_running_doctor_says_so_first_and_names_the_command_that_starts_it() {
        let scratch = scratch_dir("not-running");
        let address = nothing_listens_here().await;

        let report = doctor_at(&address, &scratch, None).await;
        let stopped = report.not_running.clone().expect("not running");
        // The command starts FailureMode at the address that was asked, not the default.
        let port = address.rsplit(':').next().unwrap().to_string();
        let start = format!("failuremode local --port {port}");
        assert_eq!(stopped.start_command, start);
        assert_eq!(
            stopped.lines(),
            vec![
                format!("FailureMode is not running: nothing answers at {address}."),
                format!("To start it, run `{start}`."),
            ]
        );
        assert_eq!(
            report.overall_line(),
            format!(
                "Overall status: NOT RUNNING: nothing answers at {address}. To start it, run `{start}`."
            )
        );
        let liveness = report.checks.iter().find(|c| c.name == "daemon_liveness").unwrap();
        assert_eq!(liveness.status, CheckStatus::Warn);
        assert_eq!(
            liveness.detail,
            format!("FailureMode is not running: nothing answers at {address}. To start it, run `{start}`.")
        );
        // The exit code rule is unchanged: a companion that is down is a warning.
        assert!(!report.has_failures());
        assert_eq!(report.overall, Overall::NeedsAttention);
        // Nothing can be said about its problems, so nothing is: least of all "none".
        assert!(report.checks.iter().all(|c| c.name != "system_problems"));
        let json = serde_json::to_value(&report).unwrap();
        assert_eq!(json["overall"], "needs_attention");
        assert_eq!(json["not_running"]["start_command"], start.as_str());

        // With a background service installed, the command is the one that starts it.
        let service_file = scratch.join("com.failuremode.plist");
        fs::write(&service_file, "").unwrap();
        let report = doctor_at(&address, &scratch, Some(&service_file)).await;
        assert_eq!(report.not_running.as_ref().unwrap().start_command, "failuremode start");
        assert!(report.overall_line().contains("To start it, run `failuremode start`."));
        let _ = fs::remove_dir_all(&scratch);
    }

    #[tokio::test]
    async fn something_else_on_the_port_is_not_taken_for_failuremode() {
        let scratch = scratch_dir("something-else");
        let (address, serving) = answering(json!({ "hello": "world" })).await;

        let report = doctor_at(&address, &scratch, None).await;
        serving.abort();
        let _ = fs::remove_dir_all(&scratch);

        let stopped = report.not_running.clone().expect("not running");
        assert!(stopped.something_else_answers);
        let liveness = report.checks.iter().find(|c| c.name == "daemon_liveness").unwrap();
        assert_eq!(liveness.status, CheckStatus::Warn);
        assert!(
            liveness.detail.starts_with(&format!(
                "FailureMode is not running: something else answers at {address}"
            )),
            "{}",
            liveness.detail
        );
        assert!(report.overall_line().starts_with("Overall status: NOT RUNNING: "));
        assert!(report.overall_line().contains("failuremode doctor --server <that address>"));
        assert!(report.checks.iter().all(|c| c.name != "system_problems"));
    }

    #[tokio::test]
    async fn the_running_line_names_the_second_review_in_plain_words() {
        let scratch = scratch_dir("plain-liveness");
        let (address, serving) = answering(json!({
            "status": "ok", "mode": "local", "version": env!("CARGO_PKG_VERSION"),
            "critic_provider": "deterministic_replay",
            "system_problem_count": 0, "system_problems": []
        }))
        .await;
        let report = doctor_at(&address, &scratch, None).await;
        serving.abort();
        let _ = fs::remove_dir_all(&scratch);

        let live = report.checks.iter().find(|c| c.name == "daemon_liveness").unwrap();
        assert_eq!(
            live.detail,
            format!("Reachable at {address}/healthz: the companion on this computer, second review by the built-in rule check")
        );
        assert!(!live.detail.contains("critic="), "{}", live.detail);
        assert!(!live.detail.contains("deterministic_replay"), "{}", live.detail);

        assert_eq!(
            second_review_words("deterministic_replay+anthropic:error").as_deref(),
            Some("the built-in rule check and a model (anthropic)")
        );
        assert_eq!(second_review_words(""), None);
    }

    #[tokio::test]
    async fn a_running_server_whose_problems_cannot_be_read_gets_a_warning() {
        let scratch = scratch_dir("unreadable-problems");
        let (address, serving) = answering(json!({
            "status": "ok", "mode": "local", "version": env!("CARGO_PKG_VERSION"),
            "system_problem_count": 3, "system_problems": []
        }))
        .await;

        let report = doctor_at(&address, &scratch, None).await;
        serving.abort();
        let _ = fs::remove_dir_all(&scratch);

        assert!(report.not_running.is_none());
        let problems = report.checks.iter().find(|c| c.name == "system_problems").unwrap();
        assert_eq!(problems.status, CheckStatus::Warn);
        assert!(problems.detail.contains("it says it has 3, but lists 0"), "{}", problems.detail);
        assert!(!report.healthy);
        assert!(report.overall_line().contains("NEEDS ATTENTION"));
    }

    #[tokio::test]
    async fn a_hub_with_no_dashboard_address_is_told_its_alerts_carry_no_link() {
        let scratch = scratch_dir("alert-links");
        let health = |mode: &str, link: serde_json::Value| {
            json!({
                "status": "ok", "mode": mode, "version": env!("CARGO_PKG_VERSION"),
                "system_problem_count": 0, "system_problems": [], "alerts_carry_a_link": link
            })
        };

        let (address, serving) = answering(health("server", json!(false))).await;
        let report = doctor_at(&address, &scratch, None).await;
        serving.abort();
        let links = report.checks.iter().find(|c| c.name == "alert_links").expect("alert_links");
        assert_eq!(links.status, CheckStatus::Info);
        assert!(links.detail.starts_with("Alerts from this hub carry no link to the dashboard"));
        assert!(links.detail.contains("Settings (Dashboard Base URL)"));
        assert!(links.detail.contains("--dashboard-url"));
        // Worth knowing, and not a fault.
        assert!(report.warnings.is_empty(), "{:?}", report.warnings);

        // A hub with an address, a companion, and an older server that does not say: no line.
        for body in [
            health("server", json!(true)),
            health("local", json!(true)),
            health("server", serde_json::Value::Null),
        ] {
            let (address, serving) = answering(body).await;
            let report = doctor_at(&address, &scratch, None).await;
            serving.abort();
            assert!(report.checks.iter().all(|c| c.name != "alert_links"));
        }
        let _ = fs::remove_dir_all(&scratch);
    }
}
