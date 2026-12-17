//! The setup tools of the tool server (`failuremode mcp`): what an assistant uses when a
//! person says "set up FailureMode".
//!
//! Three read: [`SetupContext::status`], [`SetupContext::find_agents`] and
//! [`SetupContext::draft_contract`]. Three change something: [`SetupContext::save_contract`],
//! [`SetupContext::connect_agent`] and [`SetupContext::prove_it_works`].
//!
//! Every tool that changes something works in two calls. The first changes nothing: it
//! returns exactly what would change and a confirm token. The second carries that token and
//! makes the change. A token is kept in this process's memory, is tied to the one change it
//! was given for, runs out after a few minutes and works once. If the file or the contract is
//! no longer what the preview showed, the change is refused and a new preview is needed.
//!
//! What these tools can reach is narrow on purpose. They talk to the companion over its HTTP
//! API with the key the tool server was started with, so a hub's key rules apply to them as
//! they do to anyone. The only file they write is Claude Code's user settings file, through
//! the same code `failuremode connect claude` runs. They never install or remove the
//! background service, never read or change alert destinations or keys, and never return a
//! key, a webhook address or the full path of the home folder.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use chrono::{DateTime, Duration, Utc};
use fm_capture::claude_hook::{
    apply_claude_connect, enabled_failuremode_plugin, inspect_claude_hooks, plan_claude_connect,
    undo_claude_connect, ApplyFailure, ConnectRefusal,
};
use fm_capture::claude_settings::{
    backups_removed_words, json_problem, newest_connect_backup, plain_http_address,
    resolve_settings_target, settings_text_problem, BACKUPS_KEPT,
    shell_quote,
};
use fm_core::{CriticPolicy, MissionContract, RiskTier, VerdictStatus, SAMPLE_AGENT_ID};
use fm_critic::offline_rule_capabilities;
use fm_redact::Redactor;
use fm_store::Store;
use reqwest::{Method, StatusCode};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::lifecycle::Locations;
use crate::routes::{
    contract_fields_changed, contract_state_hash, ContractDryRun, EXPECTED_CONTRACT_HEADER,
    LOOSENING_REFUSED, SETUP_TOOL_ACTOR, SETUP_TOOL_HEADER,
};
use crate::triage::{validate_contract_not_loosened, A_PERSON_CAN_CHANGE_THIS};

/// How long a preview's confirm token works.
pub const TOKEN_LIFETIME_MINUTES: i64 = 5;

/// The only agent `connect_agent` connects.
pub const CLAUDE_CODE: &str = "claude-code";

const NOTHING_CHANGED: &str = "Nothing was changed.";

/// What a tool answers: a result, or words for the person saying why not.
type ToolResult = Result<Value, String>;

/// One preview waiting for its yes.
#[derive(Debug, Clone)]
struct Pending {
    tool: &'static str,
    /// A fingerprint of the change the token was given for.
    change: String,
    /// A fingerprint of what the change would be made to, as it was at the preview.
    state: String,
    expires_at: DateTime<Utc>,
}

#[derive(Debug, Default)]
struct TokenBook {
    pending: HashMap<String, Pending>,
    used: HashSet<String>,
}

/// Everything the setup tools need to know about where they run.
pub struct SetupContext {
    server_url: String,
    api_key: Option<String>,
    locations: Locations,
    binary_path: String,
    project_dir: Option<PathBuf>,
    started_by_plugin: bool,
    token_lifetime: Duration,
    http: reqwest::Client,
    redactor: Redactor,
    tokens: Mutex<TokenBook>,
    /// True from the moment a confirm token is accepted until the tool call ends: the time
    /// in which a tool may be writing.
    changing: std::sync::atomic::AtomicBool,
    /// A fault to make on purpose, for the tests of what a fault does.
    fault: Mutex<Option<&'static str>>,
    /// Changes this tool server made, could not write to the audit log, and so took back.
    /// The audit log may not hold their end, so `setup_status` reads it here and says what
    /// happened instead of guessing that the tool server stopped.
    undone_unaudited: Mutex<HashSet<String>>,
}

impl SetupContext {
    /// `server_url` is the companion these tools talk to and the address a connected agent
    /// sends its runs to. `binary_path` is the `failuremode` program the hooks will run.
    pub fn new(
        server_url: impl Into<String>,
        api_key: Option<String>,
        locations: Locations,
        binary_path: impl Into<String>,
    ) -> Self {
        let http = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(20))
            .connect_timeout(std::time::Duration::from_millis(1500))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            server_url: server_url.into().trim().trim_end_matches('/').to_string(),
            api_key: api_key
                .map(|key| key.trim().to_string())
                .filter(|key| !key.is_empty()),
            locations,
            binary_path: binary_path.into(),
            project_dir: None,
            started_by_plugin: false,
            token_lifetime: Duration::minutes(TOKEN_LIFETIME_MINUTES),
            http,
            redactor: Redactor::with_stage("mcp_setup"),
            tokens: Mutex::new(TokenBook::default()),
            changing: std::sync::atomic::AtomicBool::new(false),
            fault: Mutex::new(None),
            undone_unaudited: Mutex::new(HashSet::new()),
        }
    }

    /// The folder the tool server was started in. Its `.claude/settings.json` and
    /// `.claude/settings.local.json` are read by `find_agents`, and never written.
    pub fn with_project_dir(mut self, dir: Option<PathBuf>) -> Self {
        self.project_dir = dir;
        self
    }

    /// True when the FailureMode plugin for Claude Code started this tool server. The plugin
    /// brings its own hooks, so Claude Code is then connected whatever the settings files
    /// say, and `connect_agent` must not add a second copy.
    pub fn with_plugin_start(mut self, started_by_plugin: bool) -> Self {
        self.started_by_plugin = started_by_plugin;
        self
    }

    /// For tests: how long a confirm token works.
    pub fn with_token_lifetime(mut self, lifetime: Duration) -> Self {
        self.token_lifetime = lifetime;
        self
    }

    // -----------------------------------------------------------------------------------
    // Words that never carry a secret or the home folder
    // -----------------------------------------------------------------------------------

    /// The companion's address without anything that could be a credential.
    fn address(&self) -> String {
        match reqwest::Url::parse(&self.server_url) {
            Ok(url) => match (url.host_str(), url.port()) {
                (Some(host), Some(port)) => format!("{}://{host}:{port}", url.scheme()),
                (Some(host), None) => format!("{}://{host}", url.scheme()),
                _ => "an address that could not be read".to_string(),
            },
            Err(_) => "an address that could not be read".to_string(),
        }
    }

    /// Text that is safe to hand to an assistant: recognised secrets are replaced with
    /// markers and the home folder is written as `~`.
    fn safe_text(&self, text: &str) -> String {
        // The home folder first: the scrubber would otherwise mask only the account name in
        // it, and leave a path nobody can read.
        let home = self.locations.home.display().to_string();
        let short = if home.len() > 1 {
            text.replace(&home, "~")
        } else {
            text.to_string()
        };
        self.redactor.scrub_str(&short).0
    }

    /// What to tell the person when the companion's health could not be read.
    fn no_answer_words(&self, why: &NoAnswer) -> String {
        let address = self.address();
        match why {
            NoAnswer::NotRunning => format!(
                "FailureMode is not running at {address}. Start it with `failuremode local` in a terminal, then try again. {NOTHING_CHANGED}"
            ),
            NoAnswer::TooSlow => format!(
                "Something is running at {address}, and it did not answer in time. If it is FailureMode, it is busy or stuck: look at the terminal it runs in, then try again. {NOTHING_CHANGED}"
            ),
            NoAnswer::SomethingElse => format!(
                "Something else is answering at {address}: its health answer is not the one FailureMode gives, so runs sent there would not be recorded. Another program is using that address. Start FailureMode on a free port with `failuremode local --port <port>`, and start this tool server with the same address. {NOTHING_CHANGED}"
            ),
            NoAnswer::AnsweredWithError(what) => format!(
                "Something is running at {address}, and it answered with an error ({what}). If it is FailureMode, look at the terminal it runs in. If another program is using that address, start the tool server with the address FailureMode is at. {NOTHING_CHANGED}"
            ),
        }
    }

    // -----------------------------------------------------------------------------------
    // Talking to the companion
    // -----------------------------------------------------------------------------------

    fn request(&self, method: Method, path: &str) -> reqwest::RequestBuilder {
        let request = self
            .http
            .request(method, format!("{}{path}", self.server_url));
        match &self.api_key {
            Some(key) => request.bearer_auth(key),
            None => request,
        }
    }

    /// One request to the companion. `Err` holds the words for the person: nothing is
    /// running at the address, or what is there did not answer.
    async fn call(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
        headers: &[(&str, String)],
    ) -> Result<(StatusCode, Value), String> {
        let mut request = self.request(method, path);
        for (name, value) in headers {
            request = request.header(*name, value);
        }
        if let Some(body) = body {
            request = request.json(body);
        }
        let response = request
            .send()
            .await
            .map_err(|err| self.no_answer_words(&NoAnswer::from_send(&err)))?;
        let status = response.status();
        let body = response.json::<Value>().await.unwrap_or(Value::Null);
        Ok((status, body))
    }

    /// The companion's health report, or why there is none: nothing is running at the
    /// address, what is there did not answer in time, or it answered and not the way a
    /// working FailureMode does.
    async fn reach(&self) -> Result<Value, NoAnswer> {
        let response = self
            .request(Method::GET, "/healthz")
            .timeout(std::time::Duration::from_secs(HEALTH_TIMEOUT_SECS))
            .send()
            .await
            .map_err(|err| NoAnswer::from_send(&err))?;
        let status = response.status();
        if !status.is_success() {
            return Err(NoAnswer::AnsweredWithError(format!("HTTP {}", status.as_u16())));
        }
        let body = match response.json::<Value>().await {
            Ok(body) => body,
            Err(err) if err.is_timeout() => return Err(NoAnswer::TooSlow),
            Err(_) => {
                return Err(NoAnswer::AnsweredWithError(
                    "its answer was not one FailureMode gives".to_string(),
                ))
            }
        };
        if is_failuremode_health(&body) {
            Ok(body)
        } else {
            Err(NoAnswer::SomethingElse)
        }
    }

    /// The health report, or the words that say why there is none.
    async fn running(&self) -> Result<Value, String> {
        self.reach().await.map_err(|why| self.no_answer_words(&why))
    }

    // -----------------------------------------------------------------------------------
    // Confirm tokens
    // -----------------------------------------------------------------------------------

    /// Ends the time in which a tool may be writing, and says whether it was running.
    pub(crate) fn change_over(&self) -> bool {
        self.changing.swap(false, std::sync::atomic::Ordering::SeqCst)
    }

    /// Makes a later tool call fail from the inside, once: `"before_any_change"` at the
    /// start of `setup_status`; `"mid_change"` in `connect_agent` after the start of the
    /// change is in the audit log and before the file is touched; `"after_the_file_changed"`
    /// in `connect_agent` after the file is written and before the end is in the audit log.
    /// Tests use it to see what a fault inside a tool does. No tool call can reach it.
    #[doc(hidden)]
    pub fn fault_next(&self, when: &'static str) {
        *self.fault.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(when);
    }

    fn fault_if_asked(&self, here: &str) {
        let mut fault = self.fault.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if *fault == Some(here) {
            *fault = None;
            drop(fault);
            panic!("a fault made on purpose by a test");
        }
    }

    fn issue_token(&self, tool: &'static str, change: String, state: String) -> String {
        let token = Uuid::new_v4().simple().to_string();
        let now = Utc::now();
        let mut book = self.tokens.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        book.pending.retain(|_, pending| pending.expires_at > now);
        book.pending.insert(
            token.clone(),
            Pending {
                tool,
                change,
                state,
                expires_at: now + self.token_lifetime,
            },
        );
        token
    }

    /// Takes a token out of the book. Whatever happens next, it cannot be used again.
    fn redeem(&self, tool: &'static str, token: &str) -> Result<Pending, String> {
        let token = token.trim();
        if token.is_empty() {
            return Err(format!(
                "Refused: confirm_token is empty. Call {tool} without confirm_token to get a preview and a token. {NOTHING_CHANGED}"
            ));
        }
        let mut book = self.tokens.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if book.used.contains(token) {
            return Err(format!(
                "Refused: this confirm token was already used. A token works once. Call {tool} without confirm_token to get a new preview. {NOTHING_CHANGED}"
            ));
        }
        let Some(pending) = book.pending.remove(token) else {
            return Err(format!(
                "Refused: this confirm token is not one this tool server gave out. Tokens are kept in memory, so one from an earlier session does not work. Call {tool} without confirm_token to get a new preview. {NOTHING_CHANGED}"
            ));
        };
        book.used.insert(token.to_string());
        if pending.expires_at <= Utc::now() {
            return Err(format!(
                "Refused: this confirm token has expired. A preview is good for {TOKEN_LIFETIME_MINUTES} minutes. Call {tool} without confirm_token to get a new preview. {NOTHING_CHANGED}"
            ));
        }
        if pending.tool != tool {
            return Err(different_change(tool));
        }
        // From here the tool may write.
        self.changing.store(true, std::sync::atomic::Ordering::SeqCst);
        Ok(pending)
    }

    // -----------------------------------------------------------------------------------
    // Claude Code on this computer
    // -----------------------------------------------------------------------------------

    /// The Claude Code settings files this computer could hold: the one for every project,
    /// then the two inside the folder the tool server was started in.
    fn settings_files(&self) -> Vec<SettingsFile> {
        let user = self.locations.claude_settings.clone();
        let mut files = vec![self.read_settings(
            &user,
            self.locations.show(&user),
            SettingsScope::User,
        )];
        if let Some(project) = &self.project_dir {
            for name in ["settings.json", "settings.local.json"] {
                let path = project.join(".claude").join(name);
                if path == user {
                    continue;
                }
                files.push(self.read_settings(
                    &path,
                    format!(".claude/{name}"),
                    SettingsScope::Project,
                ));
            }
        }

        // Claude Code takes `disableAllHooks` from the settings file that ranks highest
        // among those that set it: the project's local file, then the project's shared
        // file, then the user's. So a project can switch hooks off, or back on, whatever
        // the user's file says. Settings an organization manages rank above all three and
        // are not read here.
        let rank = |file: &SettingsFile| match (file.scope, file.shown.ends_with("settings.local.json")) {
            (SettingsScope::Project, true) => 0,
            (SettingsScope::Project, false) => 1,
            (SettingsScope::User, _) => 2,
        };
        let off_file = files
            .iter()
            .filter(|file| file.sets_hooks_off.is_some())
            .min_by_key(|file| rank(file))
            .filter(|file| file.sets_hooks_off == Some(true))
            .map(|file| file.shown.clone());
        for file in &mut files {
            file.hooks_off = off_file.is_some();
            file.working = file.complete && !file.hooks_off;
            if let (true, Some(off_file)) = (file.hooks > 0, &off_file) {
                file.why_not = Some(format!(
                    "will not run: Claude Code is told to run no hooks at all (`disableAllHooks` is on in {off_file})"
                ));
            }
            file.off_file = off_file.clone();
        }
        files
    }

    fn read_settings(&self, path: &Path, shown: String, scope: SettingsScope) -> SettingsFile {
        let mut file = SettingsFile {
            shown,
            scope,
            exists: path.exists(),
            hooks: 0,
            working: false,
            complete: false,
            hooks_off: false,
            sets_hooks_off: None,
            off_file: None,
            why_not: None,
            other_hooks: 0,
            plugin: None,
            problem: None,
        };
        // A link that leads nowhere, to a folder or round in a circle is a problem with the
        // file, whether or not anything can be read through it.
        if let Err(refusal) = resolve_settings_target(path) {
            file.exists = true;
            file.problem = Some(match refusal {
                ConnectRefusal::File(reason) => reason,
                ConnectRefusal::Other(sentence) => sentence,
            });
            return file;
        }
        if !file.exists {
            return file;
        }
        let Ok(raw) = std::fs::read_to_string(path) else {
            file.problem = Some("could not be read".to_string());
            return file;
        };
        let text = raw.strip_prefix('\u{feff}').unwrap_or(&raw);
        if !text.trim().is_empty() {
            if let Err(err) = serde_json::from_str::<Value>(text) {
                file.problem = Some(json_problem(&err).to_string());
                return file;
            }
        }
        // A file that says a key twice reads as JSON, and no edit of it is safe.
        if let Some(problem) = settings_text_problem(text) {
            file.problem = Some(self.safe_text(&problem));
            return file;
        }
        if let Ok(report) = inspect_claude_hooks(path, &self.binary_path, Some(&self.server_url)) {
            file.hooks = report.failuremode_hooks();
            file.other_hooks = report.other_hooks;
            // Whether hooks are switched off is settled once every file has been read.
            file.complete = report.complete();
            file.working = file.complete;
            file.sets_hooks_off = report.hooks_setting;
            file.why_not = report.why_incomplete().map(|why| self.safe_text(&why));
        }
        file.plugin = enabled_failuremode_plugin(path).ok().flatten();
        file
    }

    /// A path that was followed through a link, as a person would type it. The system may
    /// spell the home folder differently once links are followed, so both spellings are tried.
    fn show_real(&self, path: &Path) -> String {
        if let Ok(home) = self.locations.home.canonicalize() {
            if let Ok(rest) = path.strip_prefix(&home) {
                return format!("~/{}", rest.display());
            }
        }
        self.locations.show(path)
    }

    /// Words about a backup FailureMode made earlier beside a settings file that is now
    /// empty or broken. Empty when there is no such backup.
    fn backup_hint(&self, settings: &Path) -> String {
        match newest_connect_backup(settings) {
            Some((backup, size)) => format!(
                " A backup FailureMode made of this file earlier is beside it: {} ({size} bytes). If the file should hold what the backup holds, copy the backup over it first.",
                self.locations.show(&backup)
            ),
            None => String::new(),
        }
    }

    // -----------------------------------------------------------------------------------
    // 1. setup_status
    // -----------------------------------------------------------------------------------

    /// Where setup stands, and what is left to do. Reads only.
    pub async fn status(&self) -> ToolResult {
        self.fault_if_asked("before_any_change");
        let address = self.address();
        let files = self.settings_files();
        let claude = claude_summary(&files, self.started_by_plugin);
        let runs_in_background = self.locations.service_file.exists();

        let health = match self.reach().await {
            Ok(health) => health,
            Err(why) => {
                let not_running = why == NoAnswer::NotRunning;
                let mut left = vec![if not_running {
                    json!({
                        "step": "Start FailureMode",
                        "how": "Run `failuremode local` in a terminal and leave it open.",
                        "tool": Value::Null,
                    })
                } else {
                    json!({
                        "step": "Find out why FailureMode is not answering",
                        "how": self.no_answer_words(&why).replace(&format!(" {NOTHING_CHANGED}"), ""),
                        "tool": Value::Null,
                    })
                }];
                left.extend(claude_steps(&claude, false));
                return Ok(json!({
                    "companion": {
                        "address": address,
                        // `false` only when nothing is listening. Something that answers
                        // badly, or not in time, is running: what it is cannot be told.
                        "running": if not_running { json!(false) } else { Value::Null },
                        "answering": false,
                        "in_words": format!(
                            "{} The rest of this answer comes from files on this computer only.",
                            self.no_answer_words(&why).replace(&format!(" {NOTHING_CHANGED}"), "")
                        ),
                        "runs_in_background": runs_in_background,
                    },
                    "claude_code": claude.shown,
                    "agents": Value::Null,
                    "alerts": Value::Null,
                    "left_to_do": left,
                    "secrets": "Keys and webhook addresses are never shown here.",
                }));
            }
        };

        let kind = companion_kind(&health);
        let paused = health.get("capture_paused").and_then(Value::as_bool) == Some(true);
        let problems: Vec<String> = health
            .get("system_problems")
            .and_then(Value::as_array)
            .map(|list| {
                list.iter()
                    .filter_map(|problem| problem.get("message").and_then(Value::as_str))
                    .map(|message| self.safe_text(message))
                    .collect()
            })
            .unwrap_or_default();

        let access = self.access().await;
        let (agents, agents_note) = self.agents().await;
        let alerts = self.alerts().await;

        let mut left: Vec<Value> = Vec::new();
        if paused {
            left.push(json!({
                "step": "Turn recording back on",
                "how": "Recording is paused, so nothing is being recorded. Run `failuremode resume`.",
                "tool": Value::Null,
            }));
        }
        left.extend(claude_steps(&claude, kind == "hub"));

        let real_agents: Vec<&AgentRow> = agents.iter().filter(|agent| !agent.sample).collect();
        if claude.here && !claude.twice && real_agents.is_empty() && agents_note.is_none() {
            left.push(json!({
                "step": "Use your agent once",
                "how": "No run from a real agent has arrived yet. Restart Claude Code, then give it a task that uses a tool. The run shows up in the dashboard when the agent finishes.",
                "tool": Value::Null,
            }));
        }
        for agent in real_agents.iter().filter(|agent| !agent.has_contract) {
            left.push(json!({
                "step": format!("Write a contract for {}", agent.name),
                "how": "Optional. A contract says what the agent is for and which rules every run must keep. Draft it with propose_contract_update, then save it with save_contract.",
                "tool": "propose_contract_update",
                "then": "save_contract",
                "optional": true,
            }));
        }
        let caught_something = agents.iter().any(|agent| agent.silent_failures > 0);
        if kind != "hub" && agents_note.is_none() && !caught_something {
            left.push(json!({
                "step": "Prove it works",
                "how": "Have FailureMode make one sample run that hides a failure and see it caught. That shows FailureMode judges a hidden failure correctly, not that runs from your own agent are arriving. Skip this if you did it before and removed the sample.",
                "tool": "prove_it_works",
            }));
        }
        if kind != "hub" && !runs_in_background {
            left.push(json!({
                "step": "Keep FailureMode running",
                "how": "It only records while it is running. Run `failuremode install` yourself to start it in the background from now on. If you started FailureMode with its own --db or --port, give `failuremode install` the same ones. No tool here installs or removes the background service.",
                "tool": Value::Null,
            }));
        }
        if alerts.get("set_up").and_then(Value::as_bool) == Some(false) {
            left.push(json!({
                "step": "Set up alerts",
                "how": "Optional. Add a Slack webhook in the dashboard under Settings to be told when a failure is caught. No tool here can read or change alert settings.",
                "tool": Value::Null,
                "optional": true,
            }));
        }

        let kind_in_words = match kind {
            "hub" => "A team hub. It collects runs from many computers and needs a key.",
            "team" => "A companion on this computer that is part of a team: it sends its runs to a hub, or asks for a key.",
            _ => "A personal companion. Runs are checked and stored on this computer only.",
        };

        Ok(json!({
            "companion": {
                "address": address,
                "running": true,
                "answering": true,
                "version": health.get("version").and_then(Value::as_str).filter(|v| !v.is_empty()),
                "kind": kind,
                "kind_in_words": kind_in_words,
                "recording_paused": paused,
                "runs_in_background": runs_in_background,
                "problems": problems,
            },
            "access": access,
            "claude_code": claude.shown,
            "agents": agents.iter().map(AgentRow::shown).collect::<Vec<_>>(),
            "agents_note": agents_note,
            "alerts": alerts,
            "left_to_do": left,
            "secrets": "Keys and webhook addresses are never shown here.",
        }))
    }

    /// What the key this tool server was started with may do.
    async fn access(&self) -> Value {
        match self.call(Method::GET, "/v1/session", None, &[]).await {
            Ok((status, body)) if status.is_success() => {
                let flag = |name: &str| {
                    body.get("access")
                        .and_then(|access| access.get(name))
                        .and_then(Value::as_bool)
                        .unwrap_or(false)
                };
                json!({
                    "key_needed": body.get("auth_required").and_then(Value::as_bool).unwrap_or(false),
                    "key_given": self.api_key.is_some(),
                    "can_read_runs": flag("operator"),
                    "can_save_contracts": flag("engineering"),
                    "can_send_runs": flag("ingest"),
                })
            }
            Ok((status, _)) if status == StatusCode::UNAUTHORIZED => json!({
                "key_needed": true,
                "key_given": self.api_key.is_some(),
                "problem": if self.api_key.is_some() {
                    "The key this tool server was started with was not accepted."
                } else {
                    "This FailureMode needs a key, and the tool server was started without one. Start it with FAILUREMODE_API_KEY set."
                },
            }),
            _ => json!({ "problem": "What this tool server may do could not be read." }),
        }
    }

    /// The agents that have sent runs, and which have a contract.
    async fn agents(&self) -> (Vec<AgentRow>, Option<String>) {
        let fleet = self.call(Method::GET, "/v1/fleet/summary", None, &[]).await;
        let (status, body) = match fleet {
            Ok(reply) => reply,
            Err(_) => return (Vec::new(), Some("The agent list could not be read.".to_string())),
        };
        if !status.is_success() {
            let note = if status == StatusCode::FORBIDDEN || status == StatusCode::UNAUTHORIZED {
                "The key this tool server uses may not read the agent list. An engineer key can."
            } else {
                "The agent list could not be read."
            };
            return (Vec::new(), Some(note.to_string()));
        }

        let contracts: HashSet<(String, String)> = match self
            .call(Method::GET, "/v1/contracts", None, &[])
            .await
        {
            Ok((status, body)) if status.is_success() => body
                .get("contracts")
                .and_then(Value::as_array)
                .map(|list| {
                    list.iter()
                        .filter_map(|contract| {
                            Some((
                                contract.get("department")?.as_str()?.to_string(),
                                contract.get("agent_id")?.as_str()?.to_string(),
                            ))
                        })
                        .collect()
                })
                .unwrap_or_default(),
            _ => HashSet::new(),
        };

        let count = |agent: &Value, key: &str| agent.get(key).and_then(Value::as_u64).unwrap_or(0);
        let rows = body
            .get("agents")
            .and_then(Value::as_array)
            .map(|agents| {
                agents
                    .iter()
                    .filter_map(|agent| {
                        let name = agent.get("agent_id")?.as_str()?.to_string();
                        let department = agent
                            .get("department_id")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string();
                        let sample = agent.get("sample").and_then(Value::as_bool).unwrap_or(false);
                        Some(AgentRow {
                            raw_name: name.clone(),
                            raw_department: department.clone(),
                            // The row that counts the server's own sample runs. The name
                            // decides nothing: a real agent called the same has its own row.
                            sample,
                            // A contract belongs to the agent of that name, never to the sample.
                            has_contract: !sample && contracts.contains(&(department.clone(), name.clone())),
                            name: self.safe_text(&name),
                            department: self.safe_text(&department),
                            runs: count(agent, "total_runs"),
                            verified: count(agent, "verified_runs"),
                            nothing_to_check: count(agent, "nothing_to_check_runs"),
                            needs_review: count(agent, "caveat_runs"),
                            silent_failures: count(agent, "silent_failure_runs"),
                            last_run: agent
                                .get("last_seen_at")
                                .and_then(Value::as_str)
                                .map(str::to_string),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        (rows, None)
    }

    /// Whether any alert channel is set up. Says which kind, never where it points.
    async fn alerts(&self) -> Value {
        match self.call(Method::GET, "/v1/settings", None, &[]).await {
            Ok((status, body)) if status.is_success() => {
                let on = |key: &str| body.get(key).and_then(Value::as_bool) == Some(true);
                let mut channels = Vec::new();
                if on("slack_webhook_configured")
                    || on("slack_operator_webhook_configured")
                    || on("slack_engineering_webhook_configured")
                {
                    channels.push("Slack");
                }
                if on("webhook_configured") {
                    channels.push("a webhook");
                }
                if on("linear_api_key_configured") && on("linear_auto_create") {
                    channels.push("Linear tickets");
                }
                json!({
                    "set_up": !channels.is_empty(),
                    "channels": channels,
                })
            }
            Ok((status, _)) if status == StatusCode::FORBIDDEN || status == StatusCode::UNAUTHORIZED => json!({
                "set_up": Value::Null,
                "note": "The key this tool server uses may not read alert settings.",
            }),
            _ => json!({ "set_up": Value::Null, "note": "Alert settings could not be read." }),
        }
    }

    // -----------------------------------------------------------------------------------
    // 2. find_agents
    // -----------------------------------------------------------------------------------

    /// Looks on this computer for agent setups FailureMode can connect. Reads only, and only
    /// the settings files it names.
    pub async fn find_agents(&self) -> ToolResult {
        let files = self.settings_files();
        let claude_folder = self
            .locations
            .claude_settings
            .parent()
            .is_some_and(Path::exists);
        // The plugin connects Claude Code where it is turned on: for every project when that
        // is the user's file, for this project when it is one of the project's files or the
        // plugin started this tool server.
        let plugin_everywhere = files
            .iter()
            .any(|file| file.scope == SettingsScope::User && file.plugin.is_some());
        let plugin_project = files
            .iter()
            .any(|file| file.scope == SettingsScope::Project && file.plugin.is_some());
        let plugin_here = self.started_by_plugin || plugin_project;
        // Claude Code's own folder and settings file, as the person would write them.
        let user_file = self.locations.show(&self.locations.claude_settings);
        let user_folder = self
            .locations
            .claude_settings
            .parent()
            .map(|folder| self.locations.show(folder))
            .unwrap_or_else(|| "~/.claude".to_string());

        let found: Vec<Value> = files
            .iter()
            .map(|file| {
                let state = file.state();
                let why = file.why_not.clone().unwrap_or_default();
                let (connect_with, note) = match (file.scope, state) {
                    (_, "unreadable") => (
                        None,
                        format!(
                            "{} {}, so FailureMode will not edit it. Fix the file, then look again.",
                            file.shown,
                            file.problem.as_deref().unwrap_or("could not be read")
                        ),
                    ),
                    (_, "hooks_will_not_run") if file.hooks_off => (
                        None,
                        format!(
                            "FailureMode's hooks are in the settings file but {why}. Take `disableAllHooks` out of {} yourself. No tool here changes that setting.",
                            file.off_file.as_deref().unwrap_or("the settings file")
                        ),
                    ),
                    (_, "plugin_hooks_off") => (
                        None,
                        format!(
                            "The FailureMode plugin is on, but Claude Code is told to run no hooks at all: `disableAllHooks` is on in {}. Nothing is recorded until that setting is taken out. No tool here changes it.",
                            file.off_file.as_deref().unwrap_or("the settings file")
                        ),
                    ),
                    (SettingsScope::User, "hooks_will_not_run") if plugin_everywhere || plugin_here => (
                        None,
                        format!("FailureMode's hooks are in the settings file but {why}. Claude Code is connected through the FailureMode plugin, so run `failuremode disconnect claude` to take these hooks out."),
                    ),
                    (SettingsScope::User, "hooks_will_not_run") => (
                        Some("connect_agent"),
                        format!("FailureMode's hooks are in the settings file but {why}. connect_agent shows the repair and makes it after you say yes."),
                    ),
                    (SettingsScope::Project, "hooks_will_not_run") => (
                        None,
                        format!("FailureMode's hooks are in the settings file but {why}. FailureMode does not edit a project's own settings file: fix or remove these hooks by hand."),
                    ),
                    (_, "connected_twice") => (
                        None,
                        "Connected twice: by hooks in this file and by the FailureMode plugin, so every run is recorded twice. Run `failuremode disconnect claude` to keep only the plugin.".to_string(),
                    ),
                    (SettingsScope::User, "connected") if plugin_here => (
                        None,
                        "Connected by hooks in this file, for every project. In this project the FailureMode plugin is on as well, so this project's runs are recorded twice. Run `failuremode disconnect claude` to keep only the plugin here.".to_string(),
                    ),
                    (SettingsScope::User, "connected") => (
                        None,
                        "Connected by hooks in this file, for every project on this computer.".to_string(),
                    ),
                    (SettingsScope::Project, "connected") => (
                        None,
                        "Connected in this project by hooks in this file. Other projects on this computer are not connected by it.".to_string(),
                    ),
                    (SettingsScope::User, "connected_by_plugin") => (
                        None,
                        "Connected through the FailureMode plugin, for every project on this computer. No hooks are needed in this file.".to_string(),
                    ),
                    (SettingsScope::Project, "connected_by_plugin") => (
                        None,
                        "The FailureMode plugin is turned on in this file, so Claude Code is connected in this project. Other projects on this computer are not connected by it.".to_string(),
                    ),
                    (SettingsScope::User, _) if plugin_here && !plugin_project => (
                        None,
                        "Claude Code is connected in this session through the FailureMode plugin, which started this tool server. The settings files do not say whether the plugin is on for your other projects. Hooks in this file as well would record this session's runs twice.".to_string(),
                    ),
                    (SettingsScope::User, _) if plugin_here => (
                        None,
                        "Claude Code is connected in this project through the FailureMode plugin, not for the whole computer. Hooks in this file would connect every project and record this project's runs twice. To connect every project, turn the plugin on for your user in Claude Code.".to_string(),
                    ),
                    (SettingsScope::User, "no_file") if !claude_folder => (
                        Some("connect_agent"),
                        format!("There is no {user_folder} folder, so Claude Code may not be installed on this computer. connect_agent would create the settings file."),
                    ),
                    (SettingsScope::User, _) => (
                        Some("connect_agent"),
                        "Not connected. connect_agent adds three hooks to this file after showing you the change.".to_string(),
                    ),
                    (SettingsScope::Project, "no_file") => (None, "No such file in this project.".to_string()),
                    (SettingsScope::Project, _) => (
                        None,
                        format!("No FailureMode hooks here. FailureMode connects Claude Code for every project through {user_file}, and does not edit a project's own settings file."),
                    ),
                };
                json!({
                    "agent": "Claude Code",
                    "covers": match file.scope {
                        SettingsScope::User => "every project on this computer",
                        SettingsScope::Project => "this project only",
                    },
                    "file": file.shown,
                    "file_found": file.exists,
                    "state": state,
                    "failuremode_hooks": file.hooks,
                    "hooks_work": file.hooks > 0 && file.working,
                    "hooks_will_not_run": file.why_not,
                    "other_hooks": file.other_hooks,
                    "failuremode_plugin": file.plugin.is_some(),
                    "connect_with": connect_with,
                    "note": note,
                })
            })
            .collect();

        let companion = match self.reach().await {
            Ok(_) => Value::Null,
            Err(NoAnswer::NotRunning) => json!(format!(
                "FailureMode is not running at {}. Start it with `failuremode local` before you connect an agent.",
                self.address()
            )),
            Err(why) => json!(self
                .no_answer_words(&why)
                .replace(&format!(" {NOTHING_CHANGED}"), "")),
        };

        Ok(json!({
            "started_by_plugin": self.started_by_plugin,
            "looked_at": files.iter().map(|file| file.shown.clone()).collect::<Vec<_>>(),
            "never_read": "Only the settings files listed in looked_at are opened. Transcripts, history and project files are never read.",
            "found": found,
            "connect_by_hand": [
                {
                    "agent": "An MCP server started from a JSON config file",
                    "how": "Run `failuremode connect mcp --config <file> --server-name <name>` yourself. It rewrites that one server to start through FailureMode, after a backup.",
                    "guide": "docs/guides/cloud-agents.md",
                },
                {
                    "agent": "Grok",
                    "how": "Add the FailureMode hook commands to Grok's settings by hand.",
                    "guide": "docs/guides/grok.md",
                },
                {
                    "agent": "OpenAI, Codex and the Agents SDK",
                    "how": "Send the model traffic through `failuremode proxy`.",
                    "guide": "docs/guides/openai.md",
                },
                {
                    "agent": "A model running on this computer",
                    "how": "Put `failuremode proxy` in front of the local model server.",
                    "guide": "docs/guides/local-llm.md",
                },
                {
                    "agent": "Claude Agent SDK and Anthropic API traffic",
                    "how": "Record tools in process, or send the traffic through `failuremode proxy`.",
                    "guide": "docs/guides/claude-code.md",
                },
            ],
            "companion": companion,
        }))
    }

    // -----------------------------------------------------------------------------------
    // 3. Draft a contract (the `description` side of propose_contract_update)
    // -----------------------------------------------------------------------------------

    /// Turns a plain description or pasted Markdown into a contract in the shape FailureMode
    /// stores, and says what it could not fill and what will judge each rule. Saves nothing.
    pub async fn draft_contract(
        &self,
        description: &str,
        agent_id: Option<&str>,
        department: Option<&str>,
    ) -> ToolResult {
        let description = description.trim();
        if description.is_empty() {
            return Err(
                "Nothing to draft from: `description` is empty. Give a plain description of what the agent is for and the rules it must keep."
                    .to_string(),
            );
        }
        let (clean, scrub) = self.redactor.scrub_str(description);
        let mut draft = draft_from_words(&clean)?;
        if let Some(agent) = agent_id.map(str::trim).filter(|a| !a.is_empty()) {
            draft.contract.agent_id = agent.to_string();
        }
        if let Some(department) = department.map(str::trim).filter(|d| !d.is_empty()) {
            draft.contract.department = department.to_string();
        }
        draft.finish();

        let mut out = json!({
            "saves_nothing": true,
            "proposed_contract": draft.contract,
            "filled_from_your_words": draft.filled,
            "could_not_fill": draft.missing,
            "questions": draft.questions,
            "next": "Show the draft, what could not be filled and the questions to the person. When they agree on the contract, call save_contract with it. save_contract shows a preview first.",
        });
        merge(&mut out, rule_marks(&draft.contract));
        if scrub.secrets_scrubbed > 0 {
            out["scrubbed"] = json!("Your words held something that looks like a secret. It was replaced with a marker before the draft was written, so the draft does not hold it.");
        }

        // The saved contract, when there is one, so a draft that would loosen it is caught
        // here and not only at save time.
        if !draft.contract.agent_id.is_empty() {
            match self.saved_contract(&draft.contract).await {
                Ok(Some(existing)) => {
                    let loosens = validate_contract_not_loosened(&existing, &draft.contract)
                        .err()
                        .unwrap_or_default();
                    if !loosens.is_empty() {
                        out["loosens_saved_contract"] = json!(loosens);
                        out["warning"] = json!("This draft is looser than the contract saved for this agent. save_contract will refuse it. Keep every limit, every rule of the mission word for word and every additional section of the saved contract. Adding is fine.");
                    }
                    out["saved_contract"] = json!(existing);
                }
                Ok(None) => {}
                Err(note) => out["companion"] = json!(note),
            }
        }
        Ok(out)
    }

    /// The contract saved for the draft's agent. `Err` carries a note for the person when it
    /// could not be read.
    async fn saved_contract(&self, draft: &MissionContract) -> Result<Option<MissionContract>, String> {
        let mut path = format!("/v1/contracts/{}", url_segment(&draft.agent_id));
        if !draft.department.is_empty() {
            path.push_str(&format!("?department_id={}", url_segment(&draft.department)));
        }
        let (status, body) = self
            .call(Method::GET, &path, None, &[])
            .await
            .map_err(|why| {
                format!(
                    "The draft was not compared with a saved contract: {}",
                    why.replace(&format!(" {NOTHING_CHANGED}"), "")
                )
            })?;
        if status == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !status.is_success() {
            return Err("The saved contract could not be read with the key this tool server uses, so the draft was not compared with it.".to_string());
        }
        Ok(serde_json::from_value(body).ok())
    }

    // -----------------------------------------------------------------------------------
    // 4. save_contract
    // -----------------------------------------------------------------------------------

    /// Saves a contract. Without `confirm_token` it changes nothing and returns a preview.
    pub async fn save_contract(&self, contract: &Value, token: Option<&str>) -> ToolResult {
        const TOOL: &str = "save_contract";
        let pending = token.map(|token| self.redeem(TOOL, token)).transpose()?;

        // Names are taken without the spaces around them. `department` may be left out: the
        // companion then fills in its own, which is where its runs are stored.
        let mut contract = contract.clone();
        if let Some(fields) = contract.as_object_mut() {
            for key in ["agent_id", "department"] {
                match fields.get(key) {
                    Some(Value::String(text)) => {
                        let trimmed = text.trim().to_string();
                        fields.insert(key.to_string(), json!(trimmed));
                    }
                    None | Some(Value::Null) if key == "department" => {
                        fields.insert(key.to_string(), json!(""));
                    }
                    _ => {}
                }
            }
        }
        let contract = &contract;

        let candidate: MissionContract = serde_json::from_value(contract.clone()).map_err(|err| {
            format!(
                "The contract is not in the shape FailureMode stores: {err}. propose_contract_update returns one that is. {NOTHING_CHANGED}"
            )
        })?;
        if candidate.agent_id.is_empty() {
            return Err(format!(
                "The contract has no `agent_id`. Use the name the agent's runs appear under, such as claude-code. {NOTHING_CHANGED}"
            ));
        }
        if candidate.mission.trim().is_empty() {
            return Err(format!(
                "The contract has no `mission`. Say what the agent is for in one or two sentences. {NOTHING_CHANGED}"
            ));
        }
        // A name with a secret in it goes no further: not into an address, a log or an answer.
        if let Some(field) = crate::triage::secret_in_a_name(&self.redactor, &candidate) {
            return Err(format!(
                "Refused: the {field} holds something FailureMode recognises as a secret, such as a key or a password. A contract's {field} is a name that is shown in lists, addresses and logs. Use a name with no secret in it. {NOTHING_CHANGED}"
            ));
        }
        if let Some(too_large) = crate::triage::contract_too_large(&candidate) {
            return Err(format!("Refused: {too_large} {NOTHING_CHANGED}"));
        }

        self.running().await?;
        let session = self.require_contract_rights().await?;
        let key_department = session
            .get("department_id")
            .and_then(Value::as_str)
            .filter(|department| !department.is_empty());
        if let Some(scope) = key_department {
            if !candidate.department.is_empty() && candidate.department != scope {
                return Err(self.other_department(scope, &candidate.department));
            }
        }

        let path = format!("/v1/contracts/{}", url_segment(&candidate.agent_id));
        let tool_header = [(SETUP_TOOL_HEADER, TOOL.to_string())];
        let (status, body) = self
            .call(
                Method::PUT,
                &format!("{path}?dry_run=true"),
                Some(contract),
                &tool_header,
            )
            .await?;
        if !status.is_success() {
            return Err(self.contract_refusal(status, &body));
        }
        let dry: ContractDryRun = serde_json::from_value(body).map_err(|_| {
            format!("FailureMode at {} gave an answer this tool server could not read. It may be an older version. {NOTHING_CHANGED}", self.address())
        })?;

        let agent = self.safe_text(&dry.would_save.agent_id);
        let difference = self.safe_text(&contract_difference(dry.existing.as_ref(), &dry.would_save));
        // With a token in hand, the first question is whether the saved contract is still the
        // one the preview showed.
        if let Some(pending) = &pending {
            if pending.state != contract_state_hash(dry.existing.as_ref()) {
                return Err(changed_since_preview(TOOL, &format!("the contract saved for '{agent}'")));
            }
        }
        if !dry.loosens.is_empty() {
            return Err(format!(
                "Refused: this would loosen the contract saved for '{agent}'. Through this tool a contract can be added to and tightened. Nothing can be taken away from it, and nothing can be added that it recognises as cancelling a rule it has.\n\nWhat would loosen it:\n{}\n\nThe difference (- saved now, + asked for):\n{difference}\n\n{A_PERSON_CAN_CHANGE_THIS} {NOTHING_CHANGED}",
                dry.loosens
                    .iter()
                    .map(|reason| format!("- {}", self.safe_text(reason)))
                    .collect::<Vec<_>>()
                    .join("\n"),
            ));
        }
        if dry.existing.as_ref() == Some(&dry.would_save) {
            return Ok(json!({
                "step": "nothing_to_do",
                "message": format!("The contract saved for '{agent}' is already exactly this. {NOTHING_CHANGED}"),
                "saved_contract": dry.would_save,
            }));
        }
        let scrubbed_fields = dry
            .scrubbed
            .iter()
            .map(|field| format!("`{field}`"))
            .collect::<Vec<_>>()
            .join(", ");

        let change = fingerprint(&[TOOL, &contract_state_hash(Some(&dry.would_save))]);
        let state = contract_state_hash(dry.existing.as_ref());
        let fields_changed = contract_fields_changed(dry.existing.as_ref(), &dry.would_save);

        let Some(pending) = pending else {
            // A first contract under a name no run has come in under would apply to nothing.
            // That is said before anything else.
            let warning = if dry.existing.is_none() {
                self.first_contract_warning(&dry.would_save).await
            } else {
                None
            };
            let token = self.issue_token(TOOL, change, state);
            let what = if dry.existing.is_some() {
                format!("Replaces the contract saved for '{agent}' in department '{}'.", self.safe_text(&dry.would_save.department))
            } else {
                format!("Saves a first contract for '{agent}' in department '{}'.", self.safe_text(&dry.would_save.department))
            };
            let mut out = json!({
                "step": "preview",
                "nothing_changed_yet": true,
                "what_would_change": match &warning {
                    Some(warning) => format!("WARNING: {warning} {what}"),
                    None => what,
                },
                "warning": warning,
                "scrubbed": (!dry.scrubbed.is_empty()).then(|| format!(
                    "FailureMode found what looks like a secret in {scrubbed_fields} and replaced it with a marker. The contract shown here is exactly what would be stored: the secret itself is not kept."
                )),
                "contract_as_it_would_be_saved": dry.would_save,
                "saved_now": dry.existing,
                "fields_changed": fields_changed,
                "difference": difference,
                "undo_after": if dry.existing.is_some() {
                    UNDO_A_REPLACED_CONTRACT
                } else {
                    UNDO_A_FIRST_CONTRACT
                },
                "confirm_token": token,
                "token_good_for_minutes": TOKEN_LIFETIME_MINUTES,
                "next": format!("Show this preview to the person{}. Only if they say yes, call save_contract again with the same contract and this confirm_token. {TOKEN_NOT_PREVIEW}", if warning.is_some() { ", the warning first" } else { "" }),
            });
            merge(&mut out, rule_marks(&dry.would_save));
            return Ok(out);
        };

        if pending.state != state {
            return Err(changed_since_preview(TOOL, &format!("the contract saved for '{agent}'")));
        }
        if pending.change != change {
            return Err(different_change(TOOL));
        }

        let headers = [
            (SETUP_TOOL_HEADER, TOOL.to_string()),
            (EXPECTED_CONTRACT_HEADER, state),
        ];
        let (status, body) = self
            .call(Method::PUT, &path, Some(contract), &headers)
            .await
            .map_err(|_| {
                format!(
                    "FailureMode at {} stopped answering while the contract was being saved. Call setup_status, then save_contract without confirm_token to see whether it was saved.",
                    self.address()
                )
            })?;
        if status == StatusCode::CONFLICT {
            let message = api_message(&body);
            return Err(if message.starts_with(LOOSENING_REFUSED) {
                format!("Refused: {} {NOTHING_CHANGED}", self.safe_text(&message))
            } else {
                changed_since_preview(TOOL, &format!("the contract saved for '{agent}'"))
            });
        }
        if !status.is_success() {
            // Say what is saved now, so nobody has to guess.
            let now = self.saved_contract(&dry.would_save).await.ok().flatten();
            let state_now = if now.as_ref() == Some(&dry.would_save) {
                "The contract you approved is saved, but FailureMode reported a problem after saving it, so the change may be missing from the audit log."
            } else if now == dry.existing {
                "The contract is unchanged."
            } else {
                "The contract saved now is neither the earlier one nor the one you approved. Open the dashboard under Agents (Fleet on a hub) to check it."
            };
            return Err(format!(
                "FailureMode answered with an error (HTTP {}) while saving the contract. {state_now}",
                status.as_u16()
            ));
        }

        let saved: MissionContract = serde_json::from_value(body).unwrap_or(dry.would_save.clone());
        let mut out = json!({
            "step": "applied",
            "message": format!("Saved the contract for '{agent}'."),
            "saved_contract": saved,
            "contract_before": dry.existing,
            "fields_changed": fields_changed,
            "audit": "Recorded in the audit log as contract.upserted, with this tool's name and the fields that changed.",
            "undo": if dry.existing.is_some() {
                UNDO_A_REPLACED_CONTRACT
            } else {
                UNDO_A_FIRST_CONTRACT
            },
        });
        if !dry.scrubbed.is_empty() {
            out["scrubbed"] = json!(format!(
                "FailureMode found what looks like a secret in {scrubbed_fields} and replaced it with a marker before storing the contract. saved_contract is exactly what is stored: the secret itself was not kept."
            ));
        }
        if saved != dry.would_save {
            out["note"] = json!("FailureMode saved the contract with small differences from the preview. Compare saved_contract with what you approved.");
        }
        Ok(out)
    }

    /// What to say first about a first contract that would apply to no run: the name differs
    /// only by letter case or spacing from an agent FailureMode knows, or no run has come in
    /// under it. `None` when runs have arrived under exactly this name and department.
    async fn first_contract_warning(&self, contract: &MissionContract) -> Option<String> {
        let squash = |text: &str| {
            text.chars()
                .filter(|c| !c.is_whitespace())
                .flat_map(char::to_lowercase)
                .collect::<String>()
        };
        let alike = |a: &str, b: &str| a != b && squash(a) == squash(b);
        let name = contract.agent_id.as_str();
        let department = contract.department.as_str();
        let shown = |text: &str| self.safe_text(text);

        let (agents, agents_note) = self.agents().await;
        let with_contract: Vec<(String, String)> = match self
            .call(Method::GET, "/v1/contracts", None, &[])
            .await
        {
            Ok((status, body)) if status.is_success() => body
                .get("contracts")
                .and_then(Value::as_array)
                .map(|list| {
                    list.iter()
                        .filter_map(|contract| {
                            Some((
                                contract.get("department")?.as_str()?.to_string(),
                                contract.get("agent_id")?.as_str()?.to_string(),
                            ))
                        })
                        .collect()
                })
                .unwrap_or_default(),
            _ => Vec::new(),
        };

        let mut lines: Vec<String> = Vec::new();
        let mut near: Vec<String> = Vec::new();
        for row in agents.iter().filter(|row| alike(&row.raw_name, name)) {
            let runs = if row.runs == 1 { "1 run".to_string() } else { format!("{} runs", row.runs) };
            near.push(format!("'{}' (it has sent {runs})", shown(&row.raw_name)));
        }
        for (_, other) in with_contract.iter().filter(|(_, other)| alike(other, name)) {
            if !agents.iter().any(|row| row.raw_name == *other) {
                near.push(format!("'{}' (it has a contract)", shown(other)));
            }
        }
        near.dedup();
        if !near.is_empty() {
            lines.push(format!(
                "Look closely at the name. '{}' is not a name FailureMode knows, and it differs only by letter case or spacing from {}. Names have to match letter for letter, so this contract would not apply to that agent's runs. If that agent is the one you mean, use its name exactly.",
                shown(name),
                near.join(" and "),
            ));
        }

        let has_runs = agents
            .iter()
            .any(|row| row.raw_name == name && row.raw_department == department);
        if !has_runs {
            let elsewhere: Vec<String> = agents
                .iter()
                .filter(|row| row.raw_name == name)
                .map(|row| format!("'{}'", shown(&row.raw_department)))
                .collect();
            if let Some(note) = &agents_note {
                lines.push(format!(
                    "Whether an agent named '{}' has sent any runs could not be checked: {note}",
                    shown(name)
                ));
            } else if !elsewhere.is_empty() {
                lines.push(format!(
                    "The runs of '{}' are in the department {}, not '{}'. Department names have to match exactly too, so this contract would not apply to those runs.",
                    shown(name),
                    elsewhere.join(" and "),
                    shown(department),
                ));
            } else if near.is_empty() {
                lines.push(format!(
                    "No run has arrived from an agent named '{}'. The contract can be saved, and it will apply only to runs that arrive under exactly that name in the department '{}'.",
                    shown(name),
                    shown(department),
                ));
            }
        }
        (!lines.is_empty()).then(|| lines.join(" "))
    }

    /// Why a key that belongs to one department may not save a contract for another.
    fn other_department(&self, key_department: &str, asked: &str) -> String {
        format!(
            "Refused: the key this tool server was started with belongs to the department '{}', and this contract is for the department '{}'. A key can save contracts for its own department only. Leave `department` out to save it for '{}', or start the tool server with a key for the other department. {NOTHING_CHANGED}",
            self.safe_text(key_department),
            self.safe_text(asked),
            self.safe_text(key_department),
        )
    }

    /// On a server that asks for a key, saving a contract needs an engineer key. Returns what
    /// the server says about the key this tool server uses.
    async fn require_contract_rights(&self) -> Result<Value, String> {
        let (status, body) = self.call(Method::GET, "/v1/session", None, &[]).await?;
        if status == StatusCode::UNAUTHORIZED {
            return Err(self.contract_refusal(status, &body));
        }
        let needs_key = body.get("auth_required").and_then(Value::as_bool) == Some(true);
        let engineer = body
            .get("access")
            .and_then(|access| access.get("engineering"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if needs_key && !engineer {
            return Err(self.contract_refusal(StatusCode::FORBIDDEN, &body));
        }
        Ok(body)
    }

    /// Why a contract was not saved, in words for the person.
    fn contract_refusal(&self, status: StatusCode, body: &Value) -> String {
        if status == StatusCode::UNAUTHORIZED {
            return if self.api_key.is_some() {
                format!("Refused: FailureMode at {} did not accept the key this tool server was started with. {NOTHING_CHANGED}", self.address())
            } else {
                format!("Refused: FailureMode at {} needs a key, and this tool server was started without one. Saving a contract needs an engineer key. Start the tool server with FAILUREMODE_API_KEY set to one. {NOTHING_CHANGED}", self.address())
            };
        }
        // A key for one department asked to save for another. The server says which.
        let message = api_message(body);
        if status == StatusCode::FORBIDDEN && message.contains("scoped to department") {
            let mut quoted = message.split('\'').skip(1).step_by(2);
            if let (Some(key_department), Some(asked)) = (quoted.next(), quoted.next()) {
                return self.other_department(key_department, asked);
            }
        }
        if status == StatusCode::FORBIDDEN {
            let operator = body
                .get("access")
                .and_then(|access| access.get("operator"))
                .and_then(Value::as_bool)
                == Some(true);
            let key = if operator {
                "an operator key"
            } else {
                "a key that may not save contracts"
            };
            return format!(
                "Refused: saving a contract here needs an engineer key, and this tool server was started with {key}. An engineer or an admin can save it, in the dashboard under Agents (Fleet on a hub) or with this tool and their own key. {NOTHING_CHANGED}"
            );
        }
        if message.is_empty() {
            format!(
                "FailureMode answered with an error (HTTP {}). {NOTHING_CHANGED}",
                status.as_u16()
            )
        } else {
            format!(
                "FailureMode would not take this contract: {} {NOTHING_CHANGED}",
                self.safe_text(&message)
            )
        }
    }

    // -----------------------------------------------------------------------------------
    // 5. connect_agent
    // -----------------------------------------------------------------------------------

    /// Connects Claude Code on this computer. Without `confirm_token` it changes nothing and
    /// returns a preview. It makes the change `failuremode connect claude` makes, to the one
    /// file that command edits.
    pub async fn connect_agent(
        &self,
        store: &dyn Store,
        agent: Option<&str>,
        token: Option<&str>,
    ) -> ToolResult {
        const TOOL: &str = "connect_agent";
        let pending = token.map(|token| self.redeem(TOOL, token)).transpose()?;

        let agent = agent.map(str::trim).filter(|a| !a.is_empty()).unwrap_or(CLAUDE_CODE);
        if agent != CLAUDE_CODE {
            return Err(format!(
                "connect_agent connects Claude Code only (agent \"{CLAUDE_CODE}\"). For anything else, call find_agents: it says what to do by hand and which guide to read. {NOTHING_CHANGED}"
            ));
        }

        // The address goes into a command line a shell reads. One that is not a plain web
        // address is turned away before anything else is tried.
        if let Err(why) = plain_http_address(&self.server_url) {
            return Err(format!(
                "Refused: the FailureMode address this tool server was started with is not a plain http or https address: {why}. A hook would hand it to a shell, so it has to be a host, an optional port and nothing else. Start the tool server with a plain address, then try again. {NOTHING_CHANGED}"
            ));
        }
        let health = self.running().await?;
        if companion_kind(&health) == "hub" {
            return Err(format!(
                "Refused: this tool server is pointed at a team hub ({}). Connecting an agent changes a file on this computer and sends its runs to a companion on this computer, never straight to a hub. Start a companion here with `failuremode local`, start the tool server pointed at it, and try again. {NOTHING_CHANGED}",
                self.address()
            ));
        }

        let settings = self.locations.claude_settings.clone();
        let shown = self.locations.show(&settings);
        // With a token in hand, the first question is whether the file is still the one the
        // person saw. Anything else it has turned into since is a reason to preview again.
        if let Some(pending) = &pending {
            if pending.state != fingerprint_bytes(std::fs::read(&settings).ok().as_deref()) {
                return Err(changed_since_preview(TOOL, &shown));
            }
        }
        let files = self.settings_files();
        let Some(file) = files.iter().find(|file| file.scope == SettingsScope::User) else {
            return Err(format!("The Claude Code settings file could not be looked at. {NOTHING_CHANGED}"));
        };
        if let Some(problem) = &file.problem {
            return Err(format!(
                "Refused: {shown} {problem}, so FailureMode will not edit it. Fix the file or move it aside, then try again.{} {NOTHING_CHANGED}",
                self.backup_hint(&settings)
            ));
        }
        let plugin_everywhere = file.plugin.is_some();
        let plugin_project = files
            .iter()
            .any(|file| file.scope == SettingsScope::Project && file.plugin.is_some());
        let plugin_here = self.started_by_plugin || plugin_project;
        if plugin_everywhere || plugin_here {
            let message = if file.hooks > 0 && file.complete {
                format!("Claude Code is connected twice: by the FailureMode plugin and by hooks in {shown}, so every run is recorded twice. Run `failuremode disconnect claude` to keep only the plugin. {NOTHING_CHANGED}")
            } else if file.hooks > 0 {
                format!(
                    "Claude Code is connected through the FailureMode plugin. FailureMode's hooks are also in {shown} but {}. Run `failuremode disconnect claude` to take them out. {NOTHING_CHANGED}",
                    file.why_not.as_deref().unwrap_or("are not complete")
                )
            } else if plugin_everywhere {
                format!("Claude Code is already connected through the FailureMode plugin. Adding hooks to {shown} as well would record every run twice. {NOTHING_CHANGED}")
            } else if !plugin_project {
                format!("Claude Code is connected in this session through the FailureMode plugin, which started this tool server. The settings files do not say whether the plugin is on for your other projects. Adding hooks to {shown} as well would record this session's runs twice. {NOTHING_CHANGED}")
            } else {
                format!("Claude Code is connected in this project through the FailureMode plugin, not for the whole computer. Adding hooks to {shown} would connect every project and record this project's runs twice. To connect every project, turn the plugin on for your user in Claude Code. {NOTHING_CHANGED}")
            };
            return Ok(json!({
                "step": "nothing_to_do",
                "already_connected": plugin_everywhere,
                "connected_in_this_project": true,
                "message": message,
            }));
        }

        let plan = plan_claude_connect(&settings, &self.binary_path, &self.server_url)
            .map_err(|err| self.plan_refusal(&shown, &settings, &err))?;
        let hooks_off = file.off_file.as_ref().map(|off_file| format!(
            "Claude Code is told to run no hooks at all: `disableAllHooks` is on in {off_file}. Nothing is recorded from this project until that setting is taken out. This tool does not change it: take it out yourself."
        ));
        if !plan.changes_hooks() {
            if let Some(hooks_off) = hooks_off {
                return Ok(json!({
                    "step": "nothing_to_do",
                    "already_connected": false,
                    "message": format!("FailureMode's hooks are in {shown} but will not run. {hooks_off} {NOTHING_CHANGED}"),
                }));
            }
            if !file.complete {
                return Ok(json!({
                    "step": "nothing_to_do",
                    "already_connected": false,
                    "message": format!(
                        "FailureMode's hooks are in {shown} but {}. This tool has no repair for that. {NOTHING_CHANGED}",
                        file.why_not.as_deref().unwrap_or("are not complete")
                    ),
                }));
            }
            return Ok(json!({
                "step": "nothing_to_do",
                "already_connected": true,
                "message": format!("Claude Code is already connected: the three FailureMode hooks are in {shown}, each runs a program that is there, and each sends to this FailureMode. {NOTHING_CHANGED}"),
                "undo": "failuremode disconnect claude",
            }));
        }
        if let Some(why) = not_writable(&plan.write_path) {
            return Err(format!(
                "Refused: {shown} {why}, so FailureMode cannot change it. Make it writable, then try again. {NOTHING_CHANGED}"
            ));
        }

        let state = fingerprint_bytes(plan.before.as_deref());
        let change = fingerprint(&[
            TOOL,
            &settings.display().to_string(),
            &self.binary_path,
            &self.server_url,
            &fingerprint_bytes(Some(plan.after.as_bytes())),
        ]);
        // Hooks of ours that were in the file before this change. `failuremode disconnect
        // claude` takes those out too, so it is an exact undo only when there were none.
        let had_ours_before = file.hooks > 0;
        let real_shown = self.show_real(&plan.write_path);
        let repaired: Vec<Value> = plan
            .repaired
            .iter()
            .map(|hook| json!({
                "event": hook.event,
                "was": self.safe_text(&hook.was),
                "why": self.safe_text(&hook.why),
            }))
            .collect();
        let mut what: Vec<String> = Vec::new();
        if !plan.added_events.is_empty() {
            what.push(format!(
                "Adds {} to {shown}, the same change `failuremode connect claude` makes.",
                hook_words(&plan.added_events)
            ));
        }
        if !plan.repaired.is_empty() {
            what.push(format!(
                "Rewrites {} in {shown} that do not work.",
                match plan.repaired.len() {
                    1 => "one FailureMode hook".to_string(),
                    n => format!("{n} FailureMode hooks"),
                }
            ));
        }

        let Some(pending) = pending else {
            let token = self.issue_token(TOOL, change, state);
            what.push(if plan.before.is_some() {
format!("A timestamped backup of the file is written beside it first. No other line of the file changes. FailureMode keeps the newest {BACKUPS_KEPT} backups it made beside the file and deletes its older ones.")
            } else {
                "The file does not exist yet, so it is created, with its folder if that is missing too.".to_string()
            });
            let mut files_written = vec![real_shown.clone()];
            if plan.before.is_some() {
                files_written.push(format!("{shown}.failuremode.<time>.bak (the backup)"));
            }
            let mut out = json!({
                "step": "preview",
                "nothing_changed_yet": true,
                "file": shown,
                "file_exists": plan.before.is_some(),
                "what_would_change": what.join(" "),
                "hooks_added": plan.added_events,
                "hooks_repaired": repaired,
                "each_hook_runs": self.safe_text(&format!(
                    "{} hook --event <event> --server {}",
                    shell_quote(&self.binary_path),
                    shell_quote(&self.server_url)
                )),
                "difference": self.safe_text(&plan.difference(3)),
                "difference_shows": "Every line that changes, with three unchanged lines around each place: `-` is a line as it is now, `+` a line as it would be. What is written differs from the file as it is now only on the lines marked here. Key order, numbers, spacing and line endings stay as they are.",
                "files_written": files_written,
                "shown_as": "Your home folder is written as ~ in this preview, and recognised secrets as markers. A line that holds a secret can be spaced differently here than in the file. The file itself gets the full path and keeps its values and its spacing.",
                "undo_after": if plan.before.is_none() {
                    "Run `failuremode disconnect claude`. It takes the hooks out and leaves a settings file that holds only {}."
                } else if had_ours_before {
                    "Copy the backup named in the answer over the file. `failuremode disconnect claude` is not an exact undo here: it takes out every FailureMode hook, including the ones in the file now."
                } else {
                    "Run `failuremode disconnect claude`. It puts the file back to exactly what it is now, byte for byte, as long as nothing else changes the file or removes the backup in between. Otherwise it takes out the FailureMode hooks, with a `hooks` setting that is left empty by that, and leaves every other byte as it is."
                },
                "confirm_token": token,
                "token_good_for_minutes": TOKEN_LIFETIME_MINUTES,
                "next": format!("Show this preview to the person, the difference included. Only if they say yes, call connect_agent again with this confirm_token. {TOKEN_NOT_PREVIEW}"),
            });
            if plan.link_to.is_some() {
                out["link"] = json!(format!(
                    "{shown} is a link. The change is written to the file it points to, {real_shown}, and the link stays a link. The backup is written beside the link."
                ));
            }
            if plan.has_other_names {
                out["other_names"] = json!("This file has a second name somewhere on this computer (a hard link). The change replaces the file under this name only: the other name keeps the contents as they are now.");
            }
            if let Some(hooks_off) = hooks_off {
                out["still_will_not_record"] = json!(hooks_off);
            }
            let empty_now = plan
                .before
                .as_deref()
                .is_some_and(|bytes| bytes.iter().all(u8::is_ascii_whitespace));
            if empty_now {
                let hint = self.backup_hint(&settings);
                if !hint.is_empty() {
                    out["file_is_empty"] = json!(format!("{shown} is empty.{hint}"));
                }
            }
            return Ok(out);
        };

        if pending.state != state {
            return Err(changed_since_preview(TOOL, &shown));
        }
        if pending.change != change {
            return Err(different_change(TOOL));
        }

        // The audit log hears of the change before the file does, and of its end after. So
        // a change is never in the file with nothing in the log, even if this program is
        // stopped half-way: `setup_status` names a change that was started and not ended.
        let change_id = Uuid::new_v4().simple().to_string();
        let repaired_events: Vec<&str> = plan.repaired.iter().map(|hook| hook.event).collect();
        let started = store
            .append_audit_event(
                SETUP_TOOL_ACTOR,
                None,
                CONNECT_STARTED,
                "claude_settings",
                &shown,
                json!({
                    "tool": TOOL,
                    "agent": CLAUDE_CODE,
                    "change": change_id,
                    "file_after": fingerprint_bytes(Some(plan.after.as_bytes())),
                    "hooks_added": plan.added_events,
                    "hooks_repaired": repaired_events,
                    "file_existed": plan.before.is_some(),
                    "sends_runs_to": self.address(),
                }),
            )
            .await;
        if started.is_err() {
            return Err(format!(
                "The change could not be written to the audit log, so it was not made. {NOTHING_CHANGED}"
            ));
        }
        self.fault_if_asked("mid_change");

        // `Ok` means the file on disk was read back and is exactly the planned text.
        let result = match apply_claude_connect(&plan) {
            Ok(result) => result,
            Err(err) => {
                let words = self.connect_failed(&shown, &err);
                let outcome = match err.downcast_ref::<ApplyFailure>() {
                    Some(ApplyFailure::Stale) => "not made: the file had changed since the preview",
                    Some(ApplyFailure::NotWritten(_)) => "not made: the file could not be written",
                    Some(ApplyFailure::ChangedAfterWrite) => "made, and the file was changed by something else straight afterwards",
                    Some(ApplyFailure::UnreadableAfterWrite(_)) => "made, and the file could not be read back to check it",
                    None => "not known",
                };
                let _ = store
                    .append_audit_event(
                        SETUP_TOOL_ACTOR,
                        None,
                        CONNECT_ENDED_BADLY,
                        "claude_settings",
                        &shown,
                        json!({ "tool": TOOL, "agent": CLAUDE_CODE, "change": change_id, "outcome": outcome }),
                    )
                    .await;
                return Err(words);
            }
        };
        self.fault_if_asked("after_the_file_changed");
        let backup = result
            .backup_path
            .as_deref()
            .map(|path| self.locations.show(path));

        let audited = store
            .append_audit_event(
                SETUP_TOOL_ACTOR,
                None,
                "agent.connected",
                "claude_settings",
                &shown,
                json!({
                    "tool": TOOL,
                    "agent": CLAUDE_CODE,
                    "change": change_id,
                    "hooks_added": plan.added_events,
                    "hooks_repaired": repaired_events,
                    "file_existed": plan.before.is_some(),
                    "backup": backup,
                    "backups_removed": result.backups_removed,
                    "sends_runs_to": self.address(),
                }),
            )
            .await;
        if audited.is_err() {
            // A change that cannot be written to the audit log is taken back.
            let restored = undo_claude_connect(&plan).is_ok();
            if restored {
                if let Some(path) = &result.backup_path {
                    let _ = std::fs::remove_file(path);
                }
                self.undone_unaudited
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .insert(change_id.clone());
                // The end may still go in, if the audit log took writes again.
                let _ = store
                    .append_audit_event(
                        SETUP_TOOL_ACTOR,
                        None,
                        CONNECT_ENDED_BADLY,
                        "claude_settings",
                        &shown,
                        json!({ "tool": TOOL, "agent": CLAUDE_CODE, "change": change_id, "outcome": "undone: the audit entry for the change could not be written" }),
                    )
                    .await;
                return Err(format!(
                    "The change could not be written to the audit log, so it was taken back: {shown} is exactly as it was. {NOTHING_CHANGED}"
                ));
            }
            return Err(format!(
                "The change could not be written to the audit log, and {shown} could not be put back. The hooks are in the file now. {}",
                backup
                    .map(|path| format!("The file as it was before is at {path}: copy it over {shown} to go back."))
                    .unwrap_or_else(|| "Run `failuremode disconnect claude` to take them out.".to_string())
            ));
        }

        // One more look, the way setup_status looks: are the hooks there, and would they run?
        let now = inspect_claude_hooks(&settings, &self.binary_path, Some(&self.server_url)).ok();
        let records = now.as_ref().is_some_and(|report| report.records_runs());
        let why_not = now
            .as_ref()
            .and_then(|report| report.why_not())
            .map(|why| self.safe_text(&why));

        let mut done: Vec<String> = Vec::new();
        if !plan.added_events.is_empty() {
            done.push(format!("Added {} to {shown}.", hook_words(&plan.added_events)));
        }
        if !plan.repaired.is_empty() {
            done.push(format!(
                "Rewrote {} that did not work ({}).",
                if plan.repaired.len() == 1 { "one hook" } else { "the hooks" },
                repaired_events.join(", ")
            ));
        }
        let (undo, undo_note) = match (&backup, had_ours_before) {
            (None, _) => (
                "failuremode disconnect claude".to_string(),
                "The file did not exist before. That command takes the hooks out and leaves a settings file that holds only {}. Delete the file if you do not want it.".to_string(),
            ),
            (Some(backup), true) => (
                format!("cp {} {}", shown_for_shell(backup), shown_for_shell(&real_shown)),
                "That copies the backup over the file, which puts back exactly what was there before this change. `failuremode disconnect claude` is not an exact undo here: it takes out every FailureMode hook, including the ones that were in the file before.".to_string(),
            ),
            (Some(_), false) => (
                "failuremode disconnect claude".to_string(),
                "That command puts the file back to exactly what it was, byte for byte, as long as nothing else changes the file or removes the backup in between. Otherwise it takes out the FailureMode hooks, with a `hooks` setting that is left empty by that, and leaves every other byte as it is.".to_string(),
            ),
        };
        let mut out = json!({
            "step": "applied",
            "message": done.join(" "),
            "file": shown,
            "hooks_added": plan.added_events,
            "hooks_repaired": repaired_events,
            "checked": "The file was read back after the change and holds exactly what the preview showed.",
            "hooks_will_run": records,
            "backup": backup,
            "undo": undo,
            "undo_note": undo_note,
            "audit": "Recorded in the audit log as agent.connect_started before the file was changed and as agent.connected after.",
            "backups_kept": if result.backups_removed == 0 {
                format!("FailureMode keeps the newest {BACKUPS_KEPT} backups it made beside the file and deletes its older ones. It never deletes a backup it did not make.")
            } else {
                format!("{} It never deletes a backup it did not make.", backups_removed_words(result.backups_removed).trim())
            },
            "backups_removed": result.backups_removed,
            "next": "Restart Claude Code so it picks up the hooks. Sessions that are already open are not recorded.",
        });
        if !records {
            out["hooks_will_not_run"] = json!(why_not);
            out["next"] = json!(match (hooks_off, why_not) {
                (Some(hooks_off), _) => format!("The hooks are in the file. {hooks_off} Then restart Claude Code."),
                (None, Some(why)) => format!("The hooks are in the file but {why}. Call setup_status to see what is left."),
                (None, None) => "The hooks are in the file. Call setup_status to see whether Claude Code is connected.".to_string(),
            });
        }
        Ok(out)
    }

    /// Changes to the Claude Code settings file that the audit log says were started and
    /// never says were ended: the tool server was stopped part-way. Only ones started after
    /// the last change that did end are named, so the note goes once a later change ends.
    pub async fn unfinished_changes(&self, store: &dyn Store) -> Vec<Value> {
        let list = |action: &'static str, limit: u32| async move {
            store
                .list_audit_events_by_action(action, None, limit)
                .await
                .unwrap_or_default()
        };
        let started = list(CONNECT_STARTED, 50).await;
        if started.is_empty() {
            return Vec::new();
        }
        let mut ended = list("agent.connected", 200).await;
        ended.extend(list(CONNECT_ENDED_BADLY, 200).await);
        let change_of = |event: &fm_core::AuditEvent| {
            event.details.get("change").and_then(Value::as_str).map(str::to_string)
        };
        let ended_ids: HashSet<String> = ended.iter().filter_map(change_of).collect();
        let last_end = ended.iter().map(|event| event.seq).max().unwrap_or(i64::MIN);

        let settings = self.locations.claude_settings.clone();
        let shown = self.locations.show(&settings);
        let now = fingerprint_bytes(std::fs::read(&settings).ok().as_deref());
        let undone = self
            .undone_unaudited
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        started
            .iter()
            .filter(|event| event.seq > last_end)
            .filter(|event| change_of(event).is_some_and(|id| !ended_ids.contains(&id)))
            .map(|event| {
                let planned = event.details.get("file_after").and_then(Value::as_str);
                if change_of(event).is_some_and(|id| undone.contains(&id)) {
                    let file_now = if planned == Some(now.as_str()) {
                        format!("{shown} now holds what that change wrote again, so something else put the hooks back.")
                    } else {
                        format!("{shown} was put back exactly as it was before.")
                    };
                    return json!({
                        "tool": "connect_agent",
                        "file": event.resource_id,
                        "started_at": event.timestamp.to_rfc3339(),
                        "in_words": format!(
                            "A change to {} by connect_agent wrote the hooks, then its audit entry could not be written, so the change was undone. {file_now} Call find_agents to see the hooks that are in the file now. This note goes away after the next connect_agent change that ends.",
                            event.resource_id
                        ),
                    });
                }
                let file_says = if planned == Some(now.as_str()) {
                    format!("{shown} holds exactly what that change was going to write, so the change was made.")
                } else {
                    format!("{shown} does not hold what that change was going to write: the change was not made, or the file was changed again afterwards.")
                };
                json!({
                    "tool": "connect_agent",
                    "file": event.resource_id,
                    "started_at": event.timestamp.to_rfc3339(),
                    "in_words": format!(
                        "A change to {} by connect_agent was started and its end was never written to the audit log: the tool server stopped part-way. {file_says} Call find_agents to see the hooks that are in the file now. This note goes away after the next connect_agent change that ends.",
                        event.resource_id
                    ),
                })
            })
            .collect()
    }

    /// Why a settings file, the address or the program path was refused before anything was
    /// worked out, in words for the person.
    fn plan_refusal(&self, shown: &str, settings: &Path, err: &anyhow::Error) -> String {
        match err.downcast_ref::<ConnectRefusal>() {
            Some(ConnectRefusal::File(reason)) => format!(
                "Refused: {shown} {reason}, so FailureMode will not edit it. Fix the file or move it aside, then try again.{} {NOTHING_CHANGED}",
                self.backup_hint(settings)
            ),
            Some(ConnectRefusal::Other(sentence)) => {
                format!("Refused: {} {NOTHING_CHANGED}", self.safe_text(sentence))
            }
            None => format!(
                "Refused: {shown} is not a settings file FailureMode can edit ({}). Fix the file or move it aside, then try again. {NOTHING_CHANGED}",
                self.safe_text(&err.root_cause().to_string())
            ),
        }
    }

    /// What to say when the planned file did not end up in place.
    fn connect_failed(&self, shown: &str, err: &anyhow::Error) -> String {
        match err.downcast_ref::<ApplyFailure>() {
            Some(ApplyFailure::Stale) => changed_since_preview("connect_agent", shown),
            Some(ApplyFailure::NotWritten(why)) => format!(
                "Could not change {shown} ({}). The file is exactly as it was. {NOTHING_CHANGED}",
                self.safe_text(why)
            ),
            Some(ApplyFailure::UnreadableAfterWrite(why)) => format!(
                "FailureMode wrote the hooks to {shown}, then could not read the file back to check it ({}). The file may be unreadable now, so FailureMode cannot say whether the hooks are in it. FailureMode did nothing more. The file as it was before is in the newest backup beside it, named settings.json.failuremode.<time>.bak. Check that the file can be read, then call connect_agent without confirm_token to see where things stand.",
                self.safe_text(why)
            ),
            Some(ApplyFailure::ChangedAfterWrite) => format!(
                "FailureMode wrote the hooks to {shown}, and something else changed the file straight afterwards, so the hooks may not be in it now. FailureMode did nothing more. The file as it was before is in the newest backup beside it, named settings.json.failuremode.<time>.bak. Call connect_agent without confirm_token to see where things stand."
            ),
            None => format!(
                "Could not change {shown} ({}). Call connect_agent without confirm_token to see where things stand.",
                self.safe_text(&err.root_cause().to_string())
            ),
        }
    }

    // -----------------------------------------------------------------------------------
    // 6. prove_it_works
    // -----------------------------------------------------------------------------------

    /// Sends one labelled sample run that hides a failure, or takes the sample runs out
    /// again. Without `confirm_token` it changes nothing and returns a preview.
    pub async fn prove_it_works(&self, remove: bool, token: Option<&str>) -> ToolResult {
        const TOOL: &str = "prove_it_works";
        let pending = token.map(|token| self.redeem(TOOL, token)).transpose()?;

        let health = self.running().await?;
        if companion_kind(&health) == "hub" {
            return Err(format!(
                "Refused: this tool server is pointed at a team hub ({}). A sample run is for your own computer and is never sent to a team. Start a companion here with `failuremode local`, start the tool server pointed at it, and try again. {NOTHING_CHANGED}",
                self.address()
            ));
        }

        if remove {
            return self.remove_samples(TOOL, pending).await;
        }

        if health.get("capture_paused").and_then(Value::as_bool) == Some(true) {
            return Err(format!(
                "Recording is paused, so a sample run would not be recorded. Run `failuremode resume`, then try again. {NOTHING_CHANGED}"
            ));
        }

        let change = fingerprint(&[TOOL, "send"]);
        let Some(pending) = pending else {
            let token = self.issue_token(TOOL, change, String::new());
            return Ok(json!({
                "step": "preview",
                "nothing_changed_yet": true,
                "what_would_change": format!(
                    "Asks FailureMode at {} to make one sample run. FailureMode builds the run itself: a pretend agent named {SAMPLE_AGENT_ID} searches for open bugs, the second page fails with a rate limit error, and its answer says every bug was reviewed. FailureMode should mark it Silent failure.",
                    self.address()
                ),
                "what_this_proves": WHAT_A_SAMPLE_PROVES,
                "labelled": format!("The run is marked as a sample by FailureMode itself. Its report starts with \"{}\" wherever the report is shown, and the run carries \"sample\": true wherever it is exported, a replay fixture included. The name {SAMPLE_AGENT_ID} is only a label: a real agent with that name is an agent like any other, and its runs are never samples.", fm_core::SAMPLE_RUN_LABEL),
                "stays_here": "A sample run never raises an alert, never opens a ticket and is never sent to a team hub. It can open an issue in this computer's Inbox, apart from every real agent's issues. No rule that quiets a finding is made from it or applied to it, and it is not counted in any real agent's history.",
                "remove_after": "Call prove_it_works with remove set to true. Otherwise the sample ages out with your other runs.",
                "confirm_token": token,
                "token_good_for_minutes": TOKEN_LIFETIME_MINUTES,
                "next": format!("Show this preview to the person. Only if they say yes, call prove_it_works again with this confirm_token. {TOKEN_NOT_PREVIEW}"),
            }));
        };
        if pending.change != change {
            return Err(different_change(TOOL));
        }

        let (status, body) = self
            .call(
                Method::POST,
                "/v1/sample-runs",
                Some(&json!({ "set": "hidden_failure" })),
                &[(SETUP_TOOL_HEADER, TOOL.to_string())],
            )
            .await
            .map_err(|_| {
                format!(
                    "FailureMode at {} stopped answering while the sample run was being made. Call setup_status to see whether a sample run was recorded.",
                    self.address()
                )
            })?;
        if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
            return Err(format!(
                "Refused: FailureMode at {} did not let this tool server make a sample run. It needs an engineer key that is not tied to one department. {NOTHING_CHANGED}",
                self.address()
            ));
        }
        if status == StatusCode::CONFLICT {
            let why = body
                .get("error")
                .and_then(|error| error.get("message"))
                .and_then(Value::as_str)
                .unwrap_or("FailureMode did not make a sample run.");
            return Err(format!("{} {NOTHING_CHANGED}", self.safe_text(why).trim_end_matches(" Nothing was added.")));
        }
        if status == StatusCode::NOT_FOUND || status == StatusCode::METHOD_NOT_ALLOWED {
            return Err(format!(
                "FailureMode at {} is an older version that cannot make a sample run itself. Update it, then try again. {NOTHING_CHANGED}",
                self.address()
            ));
        }
        if !status.is_success() {
            return Err(format!(
                "FailureMode answered with an error (HTTP {}) and did not record the sample run. {NOTHING_CHANGED}",
                status.as_u16()
            ));
        }
        let empty = Value::Null;
        let body = body
            .get("runs")
            .and_then(Value::as_array)
            .and_then(|runs| runs.last())
            .unwrap_or(&empty);
        let run_id = body
            .get("run")
            .and_then(|run| run.get("id"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        if run_id.is_empty() {
            return Err(format!(
                "FailureMode at {} answered, and its answer does not name a sample run. Call setup_status to see whether one was recorded.",
                self.address()
            ));
        }

        let verdict: Option<VerdictStatus> = body
            .get("report")
            .and_then(|report| report.get("status"))
            .and_then(|status| serde_json::from_value(status.clone()).ok());
        let why = body
            .get("report")
            .and_then(|report| report.get("operator"))
            .and_then(|operator| operator.get("what_happened"))
            .and_then(Value::as_str)
            .map(|text| self.safe_text(text))
            .unwrap_or_default();
        let caught = verdict == Some(VerdictStatus::SilentFailure);
        let verdict_in_words = match verdict {
            Some(VerdictStatus::SilentFailure) => "Silent failure",
            Some(VerdictStatus::Caveat) => "Needs review",
            Some(VerdictStatus::Healthy) => "Verified",
            None => "unknown",
        };
        Ok(json!({
            "step": "applied",
            "caught": caught,
            "verdict": verdict,
            "verdict_in_words": verdict_in_words,
            "why": why,
            "message": if caught {
                "FailureMode caught it: the sample agent said every bug was reviewed while its second page had failed.".to_string()
            } else {
                format!("The sample was not flagged. FailureMode recorded the run and its verdict is \"{verdict_in_words}\", not \"Silent failure\". The sample is built to be caught, so this is not what should happen. Open the run with dashboard_link to see what was checked.")
            },
            "what_this_proves": WHAT_A_SAMPLE_PROVES,
            "run_id": run_id,
            "agent": SAMPLE_AGENT_ID,
            "sample": true,
            "dashboard_link": format!("{}/?run={run_id}", self.address()),
            "alerts": "No alert was sent and no ticket was opened. A sample run never does either, and it is never sent to a team hub.",
            "audit": "Recorded in the audit log as run.ingested, marked as a sample made for this tool.",
            "remove": "To take the sample out again, call prove_it_works with remove set to true. Otherwise it ages out with your other runs.",
        }))
    }

    async fn remove_samples(&self, tool: &'static str, pending: Option<Pending>) -> ToolResult {
        let (status, body) = self
            .call(Method::GET, "/v1/sample-runs", None, &[])
            .await?;
        if status == StatusCode::NOT_FOUND || status == StatusCode::METHOD_NOT_ALLOWED {
            return Err(format!(
                "FailureMode at {} is an older version that keeps no mark on its sample runs, so this tool cannot tell them from other runs. Update it, then try again. {NOTHING_CHANGED}",
                self.address()
            ));
        }
        if !status.is_success() {
            return Err(format!(
                "FailureMode at {} did not let this tool server count the sample runs (HTTP {}). {NOTHING_CHANGED}",
                self.address(),
                status.as_u16()
            ));
        }
        let total = body.get("runs").and_then(Value::as_u64).unwrap_or(0);
        if total == 0 {
            return Ok(json!({
                "step": "nothing_to_do",
                "message": format!("There are no sample runs to remove. {NOTHING_CHANGED}"),
            }));
        }
        let state = total.to_string();
        let change = fingerprint(&[tool, "remove"]);
        let (runs_word, them, they) = if total == 1 {
            ("sample run", "it", "it")
        } else {
            ("sample runs", "them", "they")
        };

        let Some(pending) = pending else {
            let token = self.issue_token(tool, change, state);
            return Ok(json!({
                "step": "preview",
                "nothing_changed_yet": true,
                "what_would_change": format!(
                    "Deletes {total} {runs_word}, the notes on {them} and the issues {they} opened. Only runs FailureMode marked as samples when it made them are deleted. No other run is touched, whatever its agent is called. The audit log keeps its record that the samples were made."
                ),
                "cannot_be_undone": true,
                "confirm_token": token,
                "token_good_for_minutes": TOKEN_LIFETIME_MINUTES,
                "next": format!("Show this preview to the person. Only if they say yes, call prove_it_works again with remove set to true and this confirm_token. {TOKEN_NOT_PREVIEW}"),
            }));
        };
        if pending.change != change {
            return Err(different_change(tool));
        }
        if pending.state != state {
            return Err(changed_since_preview(tool, "the list of sample runs"));
        }

        let (status, body) = self
            .call(
                Method::DELETE,
                "/v1/sample-runs",
                None,
                &[(SETUP_TOOL_HEADER, tool.to_string())],
            )
            .await
            .map_err(|_| {
                format!(
                    "FailureMode at {} stopped answering while the sample runs were being removed. Call setup_status to see whether they are gone.",
                    self.address()
                )
            })?;
        if !status.is_success() {
            return Err(format!(
                "FailureMode answered with an error (HTTP {}) and did not remove the sample runs. {NOTHING_CHANGED}",
                status.as_u16()
            ));
        }
        Ok(json!({
            "step": "applied",
            "message": format!("Removed the {runs_word}."),
            "runs_removed": body.get("runs_removed"),
            "issues_removed": body.get("issues_removed"),
            "audit": "Recorded in the audit log as sample_runs.removed.",
        }))
    }
}

// ---------------------------------------------------------------------------------------
// Small pieces
// ---------------------------------------------------------------------------------------

fn different_change(tool: &str) -> String {
    format!(
        "Refused: this confirm token is for a different change than the one in this call. Call {tool} without confirm_token to preview this change. {NOTHING_CHANGED}"
    )
}

fn changed_since_preview(tool: &str, what: &str) -> String {
    format!(
        "Refused: {what} changed after the preview, so the preview no longer shows what would happen. Call {tool} without confirm_token to get a new preview. {NOTHING_CHANGED}"
    )
}

fn fingerprint(parts: &[&str]) -> String {
    let mut hasher = Sha256::new();
    for part in parts {
        hasher.update((part.len() as u64).to_le_bytes());
        hasher.update(part.as_bytes());
    }
    hex::encode(hasher.finalize())
}

fn fingerprint_bytes(bytes: Option<&[u8]>) -> String {
    match bytes {
        None => "no-file".to_string(),
        Some(bytes) => hex::encode(Sha256::digest(bytes)),
    }
}

/// The message of an API error body: `{"error": {"message": ...}}`.
fn api_message(body: &Value) -> String {
    body.get("error")
        .and_then(|error| error.get("message"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

/// A value made safe to put in a URL path or query.
fn url_segment(raw: &str) -> String {
    let mut out = String::new();
    for byte in raw.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn merge(target: &mut Value, extra: Value) {
    if let (Some(target), Value::Object(extra)) = (target.as_object_mut(), extra) {
        target.extend(extra);
    }
}

/// `personal`, `team` or `hub`, from a health report.
fn companion_kind(health: &Value) -> &'static str {
    let flag = |key: &str| health.get(key).and_then(Value::as_bool) == Some(true);
    if health.get("mode").and_then(Value::as_str) == Some("server") {
        "hub"
    } else if flag("sync_enabled") || flag("auth_required") {
        "team"
    } else {
        "personal"
    }
}

fn hook_words(events: &[&'static str]) -> String {
    match events.len() {
        1 => format!("one hook ({})", events[0]),
        2 => format!("two hooks ({})", events.join(", ")),
        _ => format!("three hooks ({})", events.join(", ")),
    }
}

/// Why a settings file cannot be written, when that can be told without writing.
fn not_writable(path: &Path) -> Option<&'static str> {
    if path.exists() {
        if std::fs::OpenOptions::new().append(true).open(path).is_err() {
            return Some("is read-only");
        }
        return None;
    }
    // A new file needs a folder it can be created in: the nearest one that exists.
    let folder = path.ancestors().skip(1).find(|folder| folder.exists())?;
    std::fs::metadata(folder)
        .ok()
        .filter(|meta| meta.permissions().readonly())
        .map(|_| "is in a folder that is read-only")
}

/// A path shown to a person, made safe to paste into a shell. A path that starts with `~/`
/// keeps its `~`, which the shell turns back into the home folder.
fn shown_for_shell(shown: &str) -> String {
    match shown.strip_prefix("~/") {
        Some(rest) => format!("~/{}", shell_quote(rest)),
        None => shell_quote(shown),
    }
}

/// Lines only in `before` start with `- `, lines only in `after` with `+ `, and up to
/// `context` unchanged lines are kept around each change. Gaps are shown as `...`.
pub fn line_difference(before: &str, after: &str, context: usize) -> String {
    let a: Vec<&str> = before.lines().collect();
    let b: Vec<&str> = after.lines().collect();

    // The lines both texts start and end with are the same by definition. Only the middle
    // is compared, so a long text with a small change stays cheap.
    let head = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let tail = a[head..]
        .iter()
        .rev()
        .zip(b[head..].iter().rev())
        .take_while(|(x, y)| x == y)
        .count();
    let (mid_a, mid_b) = (&a[head..a.len() - tail], &b[head..b.len() - tail]);

    let mut ops: Vec<(char, &str)> = a[..head].iter().map(|line| (' ', *line)).collect();
    if mid_a.len().saturating_mul(mid_b.len()) > 4_000_000 {
        // Too much changed to line the two up. Every line that goes and every line that
        // comes is still shown.
        ops.extend(mid_a.iter().map(|line| ('-', *line)));
        ops.extend(mid_b.iter().map(|line| ('+', *line)));
    } else {
        // Longest common subsequence, from the ends, so the walk below goes forwards.
        let width = mid_b.len() + 1;
        let mut lcs = vec![0u32; (mid_a.len() + 1) * width];
        for i in (0..mid_a.len()).rev() {
            for j in (0..mid_b.len()).rev() {
                lcs[i * width + j] = if mid_a[i] == mid_b[j] {
                    lcs[(i + 1) * width + j + 1] + 1
                } else {
                    lcs[(i + 1) * width + j].max(lcs[i * width + j + 1])
                };
            }
        }
        let (mut i, mut j) = (0, 0);
        while i < mid_a.len() && j < mid_b.len() {
            if mid_a[i] == mid_b[j] {
                ops.push((' ', mid_a[i]));
                i += 1;
                j += 1;
            } else if lcs[(i + 1) * width + j] >= lcs[i * width + j + 1] {
                ops.push(('-', mid_a[i]));
                i += 1;
            } else {
                ops.push(('+', mid_b[j]));
                j += 1;
            }
        }
        ops.extend(mid_a[i..].iter().map(|line| ('-', *line)));
        ops.extend(mid_b[j..].iter().map(|line| ('+', *line)));
    }
    ops.extend(a[a.len() - tail..].iter().map(|line| (' ', *line)));

    if ops.iter().all(|(kind, _)| *kind == ' ') {
        return "(no difference)".to_string();
    }

    let changed: Vec<usize> = ops
        .iter()
        .enumerate()
        .filter(|(_, (kind, _))| *kind != ' ')
        .map(|(at, _)| at)
        .collect();
    let near = |at: usize| {
        let from = changed.partition_point(|change| change + context < at);
        changed.get(from).is_some_and(|change| change.abs_diff(at) <= context)
    };

    let mut out = String::new();
    let mut skipped = false;
    for (at, (kind, line)) in ops.iter().enumerate() {
        if *kind != ' ' || near(at) {
            if skipped {
                out.push_str("  ...\n");
                skipped = false;
            }
            out.push(*kind);
            out.push(' ');
            out.push_str(line);
            out.push('\n');
        } else {
            skipped = true;
        }
    }
    if skipped {
        out.push_str("  ...\n");
    }
    out
}

/// The difference between the saved contract and a new one, as pretty JSON lines.
fn contract_difference(existing: Option<&MissionContract>, candidate: &MissionContract) -> String {
    let pretty = |contract: &MissionContract| {
        format!("{}\n", serde_json::to_string_pretty(contract).unwrap_or_default())
    };
    let before = existing.map(pretty).unwrap_or_default();
    line_difference(&before, &pretty(candidate), 1)
}

// ---------------------------------------------------------------------------------------
// Claude Code settings files
// ---------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SettingsScope {
    User,
    Project,
}

#[derive(Debug, Clone)]
struct SettingsFile {
    /// The file as shown to a person: `~/.claude/settings.json` or `.claude/settings.json`.
    shown: String,
    scope: SettingsScope,
    exists: bool,
    /// FailureMode hook commands in the file, working or not.
    hooks: usize,
    /// True when all three hooks are there, each runs a program that exists, each sends to
    /// the companion this tool server talks to, and hooks are not switched off.
    working: bool,
    /// True when all three hooks are there and would work, leaving aside whether hooks are
    /// switched off.
    complete: bool,
    /// True when Claude Code is told to run no hooks at all in this project, by this file
    /// or by another one that ranks above it.
    hooks_off: bool,
    /// What this file itself says for `disableAllHooks`, when it says anything.
    sets_hooks_off: Option<bool>,
    /// The file that switches hooks off for this project, when one does.
    off_file: Option<String>,
    /// Why the hooks in the file would not record a run, when there are some and they
    /// would not.
    why_not: Option<String>,
    /// Hook commands that belong to something else. They are counted, never read out.
    other_hooks: usize,
    plugin: Option<String>,
    problem: Option<String>,
}

impl SettingsFile {
    fn state(&self) -> &'static str {
        if self.problem.is_some() {
            "unreadable"
        } else if !self.exists {
            "no_file"
        } else if self.hooks > 0 && !self.working {
            "hooks_will_not_run"
        } else if self.hooks > 0 && self.plugin.is_some() {
            "connected_twice"
        } else if self.hooks > 0 {
            "connected"
        } else if self.plugin.is_some() && self.hooks_off {
            "plugin_hooks_off"
        } else if self.plugin.is_some() {
            "connected_by_plugin"
        } else {
            "not_connected"
        }
    }
}

struct ClaudeSummary {
    /// Connected for every project on this computer.
    connected: bool,
    /// Connected in the project the tool server was started in, at least.
    here: bool,
    /// Known to be connected in this project and nowhere else.
    only_this_project: bool,
    twice: bool,
    user_problem: Option<String>,
    /// The user's file holds hooks of ours that do not work: the file, and what is wrong.
    broken: Option<(String, String)>,
    /// Hooks or the plugin are set up, and a settings file tells Claude Code to run no
    /// hooks in this project: that file.
    switched_off_by: Option<String>,
    shown: Value,
}

fn claude_summary(files: &[SettingsFile], started_by_plugin: bool) -> ClaudeSummary {
    let user = files.iter().find(|file| file.scope == SettingsScope::User);
    let projects = || files.iter().filter(|file| file.scope == SettingsScope::Project);
    let hooks: usize = files.iter().map(|file| file.hooks).sum();
    // Hooks that are all there and would run, leaving aside whether hooks are switched off.
    let user_complete = user.is_some_and(|file| file.hooks > 0 && file.complete);
    let project_complete = projects().any(|file| file.hooks > 0 && file.complete);
    let plugin_everywhere = user.is_some_and(|file| file.plugin.is_some());
    let plugin_project = projects().any(|file| file.plugin.is_some());
    // Started by the plugin with no settings file saying where it is on: this session is
    // recorded, and how far the plugin reaches is not known.
    let plugin_session = started_by_plugin && !plugin_everywhere && !plugin_project;
    let plugin_here = plugin_project || plugin_session;
    let plugin = plugin_everywhere || plugin_here;

    // `disableAllHooks` stops hooks from a settings file and from a plugin alike. The file
    // that decides for this project was worked out when the files were read. For other
    // projects the user's own file decides, unless they say otherwise themselves.
    let off_here: Option<String> = files.iter().find_map(|file| file.off_file.clone());
    let user_off = user.is_some_and(|file| file.sets_hooks_off == Some(true));
    let set_up = user_complete || project_complete || plugin;
    let switched_off_by = off_here.clone().filter(|_| set_up);

    let user_hooks = user_complete && off_here.is_none();
    let project_hooks = project_complete && off_here.is_none();
    let connected = (user_complete || plugin_everywhere) && !user_off;
    let here = set_up && off_here.is_none();
    let twice = (user_hooks || project_hooks) && plugin;
    let user_problem = user.and_then(|file| {
        file.problem
            .as_ref()
            .map(|problem| format!("{} {problem}", file.shown))
    });
    let broken_file = files.iter().find(|file| file.hooks > 0 && !file.working);
    let will_not_run = broken_file.map(|file| {
        format!(
            "FailureMode's hooks are in the settings file but {}.",
            file.why_not.as_deref().unwrap_or("are not complete")
        )
    });
    let user_file = user.map_or("~/.claude/settings.json", |file| file.shown.as_str());
    let how = if let Some(off_file) = &switched_off_by {
        if connected {
            format!("Connected for the other projects on this computer, but hooks are switched off in this project: `disableAllHooks` is on in {off_file}. Nothing is recorded from this project until that setting is taken out.")
        } else if user_complete || project_complete {
            format!("Not connected. FailureMode's hooks are in the settings file but will not run: Claude Code is told to run no hooks at all (`disableAllHooks` is on in {off_file}).")
        } else {
            format!("Not connected. The FailureMode plugin is on but will not run: Claude Code is told to run no hooks at all (`disableAllHooks` is on in {off_file}).")
        }
    } else if here && user_off {
        format!("Connected in this project only. `disableAllHooks` is on in {user_file}, and this project's own settings file turns hooks back on. Other projects are not recorded.")
    } else if twice {
        "Connected twice: by hooks in a settings file and by the FailureMode plugin, so every run is recorded twice. Run `failuremode disconnect claude` to keep only the plugin.".to_string()
    } else if plugin_everywhere && off_here.is_none() {
        "Connected through the FailureMode plugin, for every project on this computer.".to_string()
    } else if user_hooks {
        format!("Connected by hooks in {user_file}, for every project on this computer.")
    } else if plugin_project && off_here.is_none() {
        "Connected in this project through the FailureMode plugin. This is not for the whole computer: other projects are not connected.".to_string()
    } else if plugin_session && off_here.is_none() {
        "Connected in this session through the FailureMode plugin, which started this tool server. The settings files this tool reads do not say whether the plugin is on for your other projects.".to_string()
    } else if project_hooks {
        "Connected in this project by hooks in its own settings file. This is not for the whole computer: other projects are not connected.".to_string()
    } else if let Some(will_not_run) = &will_not_run {
        format!("Not connected. {will_not_run}")
    } else {
        "Not connected on this computer.".to_string()
    };
    let broken = user
        .filter(|file| file.hooks > 0 && !file.working)
        .map(|file| {
            (
                file.shown.clone(),
                file.why_not.clone().unwrap_or_else(|| "are not complete".to_string()),
            )
        });
    ClaudeSummary {
        connected,
        here,
        only_this_project: !connected && !plugin_session && here && (plugin_project || project_hooks || user_off),
        twice,
        user_problem: user_problem.clone(),
        broken,
        switched_off_by: switched_off_by.clone(),
        shown: json!({
            "connected": connected,
            "connected_in_this_project": here,
            "connected_twice": twice,
            "in_words": how,
            "failuremode_hooks": hooks,
            "hooks_will_not_run": will_not_run.or_else(|| switched_off_by.as_ref().map(|off_file| format!(
                "The FailureMode plugin is on but will not run: Claude Code is told to run no hooks at all (`disableAllHooks` is on in {off_file})."
            ))),
            "hooks_switched_off_by": switched_off_by,
            "failuremode_plugin": plugin,
            "files": files
                .iter()
                .map(|file| json!({
                    "file": file.shown,
                    "found": file.exists,
                    "state": file.state(),
                    "failuremode_hooks": file.hooks,
                    "hooks_work": file.hooks > 0 && file.working,
                    "sets_disable_all_hooks": file.sets_hooks_off,
                }))
                .collect::<Vec<_>>(),
            "problem": user_problem,
            "note": format!("`connected` is about every project on this computer, `connected_in_this_project` about the folder this tool server was started in. A plugin turned on by an organization or for one session is not written in these files. Claude Code takes `disableAllHooks` from the file that ranks highest among those that set it: .claude/settings.local.json, then .claude/settings.json, then {user_file}. Settings managed by an organization rank above all three and are not read here."),
        }),
    }
}

/// The steps about connecting Claude Code that are still open.
fn claude_steps(claude: &ClaudeSummary, hub: bool) -> Vec<Value> {
    if claude.twice {
        return vec![json!({
            "step": "Stop recording every Claude Code run twice",
            "how": "Claude Code is connected by the FailureMode plugin and by hooks in a settings file. Run `failuremode disconnect claude` to keep only the plugin.",
            "tool": Value::Null,
        })];
    }
    if let Some(off_file) = &claude.switched_off_by {
        return vec![json!({
            "step": "Let Claude Code run hooks",
            "how": format!("FailureMode is set up but will not run: Claude Code is told to run no hooks at all (`disableAllHooks` is on in {off_file}). Take that setting out of {off_file} yourself. No tool here changes it."),
            "tool": Value::Null,
        })];
    }
    if claude.connected {
        return Vec::new();
    }
    if let Some(problem) = &claude.user_problem {
        return vec![json!({
            "step": "Fix the Claude Code settings file",
            "how": format!("{problem}, so FailureMode will not edit it. Fix the file, then connect."),
            "tool": Value::Null,
        })];
    }
    if let Some((file, why)) = &claude.broken {
        if claude.here {
            return vec![json!({
                "step": "Take out the leftover hooks",
                "how": format!("FailureMode's hooks are in the settings file but {why}. This project is connected through the plugin, so run `failuremode disconnect claude` to take them out of {file}."),
                "tool": Value::Null,
            })];
        }
        return vec![json!({
            "step": "Repair the Claude Code hooks",
            "how": format!("FailureMode's hooks are in the settings file but {why}. connect_agent shows the repair to {file} and makes it after you say yes."),
            "tool": "connect_agent",
        })];
    }
    if claude.here && !claude.only_this_project {
        return Vec::new();
    }
    if claude.here {
        return vec![json!({
            "step": "Connect Claude Code for your other projects",
            "how": "Optional. Claude Code is connected in this project only. To record every project, turn the FailureMode plugin on for your user in Claude Code. Do not use connect_agent for this: hooks in your own Claude Code settings file on top of the plugin would record this project's runs twice.",
            "tool": Value::Null,
            "optional": true,
        })];
    }
    if hub {
        return vec![json!({
            "step": "Connect an agent",
            "how": "This tool server is pointed at a team hub. Agents are connected to a companion on each person's own computer: start one with `failuremode local` and start the tool server pointed at it.",
            "tool": "find_agents",
        })];
    }
    vec![json!({
        "step": "Connect an agent",
        "how": "Claude Code is not connected on this computer. connect_agent connects it after showing you the change. For any other agent, find_agents says what to do by hand.",
        "tool": "connect_agent",
        "see_also": "find_agents",
    })]
}

struct AgentRow {
    /// The name and department exactly as stored, for comparing. Never shown.
    raw_name: String,
    raw_department: String,
    name: String,
    department: String,
    sample: bool,
    has_contract: bool,
    runs: u64,
    verified: u64,
    nothing_to_check: u64,
    needs_review: u64,
    silent_failures: u64,
    last_run: Option<String>,
}

impl AgentRow {
    fn shown(&self) -> Value {
        json!({
            "name": self.name,
            "department": self.department,
            "sample": self.sample,
            "has_contract": self.has_contract,
            "runs": self.runs,
            "last_run": self.last_run,
            "verdicts": {
                "verified": self.verified,
                "nothing_to_check": self.nothing_to_check,
                "needs_review": self.needs_review,
                "silent_failure": self.silent_failures,
            },
        })
    }
}

// ---------------------------------------------------------------------------------------
// Drafting a contract from words
// ---------------------------------------------------------------------------------------

struct Draft {
    contract: MissionContract,
    /// Fields set from the person's own words, with the words that set them.
    filled: Vec<Value>,
    missing: Vec<Value>,
    questions: Vec<String>,
    risk_stated: bool,
}

impl Draft {
    fn fill(&mut self, field: &str, value: Value, from: &str) {
        self.filled.push(json!({ "field": field, "value": value, "from": from.trim() }));
    }

    fn ask(&mut self, field: &str, draft_value: Value, question: &str) {
        self.missing.push(json!({ "field": field, "draft_uses": draft_value }));
        self.questions.push(question.to_string());
    }

    /// Lists what the words did not say, with the question that would settle each.
    fn finish(&mut self) {
        if self.contract.agent_id.trim().is_empty() {
            self.ask(
                "agent_id",
                json!(""),
                "Which agent is this for? Use the name its runs appear under, such as claude-code.",
            );
        }
        if self.contract.mission.trim().is_empty() {
            self.ask(
                "mission",
                json!(""),
                "What is the agent for, in one or two sentences? Include the limits that matter.",
            );
        }
        if !self.risk_stated {
            self.ask(
                "risk_tier",
                json!(self.contract.risk_tier),
                "What happens if this agent is quietly wrong? That sets the risk tier: low, medium, high or critical. The draft says medium.",
            );
        }
        let invariants = self.contract.invariants.clone();
        if invariants.required_tools.is_empty() {
            self.ask(
                "invariants.required_tools",
                json!([]),
                "Which tools must it call on every run, if any?",
            );
        }
        if !invariants.disallow_zero_results {
            self.ask(
                "invariants.disallow_zero_results",
                json!(false),
                "Is an empty answer ever correct? If it never is, an empty run can be flagged.",
            );
        }
        if invariants.min_output_count.is_none() {
            self.ask(
                "invariants.min_output_count",
                Value::Null,
                "Is there a fewest number of items a healthy run returns?",
            );
        }
        if !invariants.require_pagination_exhaustion {
            self.ask(
                "invariants.require_pagination_exhaustion",
                json!(false),
                "Must it read every page a tool offers?",
            );
        }
        if self.contract.department.trim().is_empty() {
            self.missing.push(json!({
                "field": "department",
                "draft_uses": "",
                "note": "Left empty: FailureMode fills in its default department when the contract is saved.",
            }));
        }
    }
}

/// Builds a draft from a description. A pasted contract in JSON is taken as it is.
fn draft_from_words(text: &str) -> Result<Draft, String> {
    let mut draft = Draft {
        contract: MissionContract::default(),
        filled: Vec::new(),
        missing: Vec::new(),
        questions: Vec::new(),
        risk_stated: false,
    };

    if text.trim_start().starts_with('{') {
        let pasted: Value = serde_json::from_str(text).map_err(|err| {
            format!("The description starts like JSON but is not valid JSON: {err}.")
        })?;
        draft.risk_stated = pasted.get("risk_tier").is_some();
        let mut pasted = pasted;
        if let Some(object) = pasted.as_object_mut() {
            for key in ["agent_id", "mission", "department"] {
                object.entry(key).or_insert_with(|| json!(""));
            }
        }
        draft.contract = serde_json::from_value(pasted).map_err(|err| {
            format!("The pasted contract is not in the shape FailureMode stores: {err}.")
        })?;
        draft.fill("(whole contract)", json!("pasted JSON"), "the pasted contract");
        return Ok(draft);
    }

    let mut mission_parts: Vec<String> = Vec::new();
    for raw_line in text.lines() {
        let line = raw_line
            .trim()
            .trim_start_matches(['#', '>', '-', '*', '+'])
            .trim();
        let line = line.trim_matches(|c: char| c == '*' || c == '_').trim();
        if line.is_empty() {
            continue;
        }
        if let Some((key, value)) = line.split_once(':') {
            let key = key
                .trim()
                .trim_matches(|c: char| c == '*' || c == '_' || c == '`')
                .to_ascii_lowercase()
                .replace(['_', '-'], " ");
            let value = value
                .trim()
                .trim_matches(|c: char| c == '*' || c == '_' || c == '`')
                .trim();
            if !value.is_empty() && labelled_field(&mut draft, &key, value, raw_line) {
                continue;
            }
        }
        mission_parts.push(line.to_string());
    }

    let mut mission = String::new();
    for part in &mission_parts {
        if !mission.is_empty() {
            mission.push(' ');
        }
        mission.push_str(part);
        if !part.ends_with(['.', '!', '?', ';', ':']) {
            mission.push('.');
        }
    }
    draft.contract.mission = mission;

    limits_from_words(&mut draft, &mission_parts);
    Ok(draft)
}

/// Takes a `Key: value` line when the key names a contract field. True when it was used.
fn labelled_field(draft: &mut Draft, key: &str, value: &str, line: &str) -> bool {
    match key {
        "agent" | "agent id" | "agent name" => {
            draft.contract.agent_id = value.to_string();
            draft.fill("agent_id", json!(value), line);
        }
        "department" | "dept" => {
            draft.contract.department = value.to_string();
            draft.fill("department", json!(value), line);
        }
        "risk" | "risk tier" | "risk level" => {
            let Some(tier) = risk_tier_named(value) else {
                return false;
            };
            draft.contract.risk_tier = tier;
            draft.risk_stated = true;
            draft.fill("risk_tier", json!(tier), line);
        }
        "repo" | "repository" | "source repo" => {
            draft.contract.source_repo = Some(value.to_string());
            draft.fill("source_repo", json!(value), line);
        }
        "team" | "owner" | "owner team" => {
            draft.contract.owner_team = Some(value.to_string());
            draft.fill("owner_team", json!(value), line);
        }
        _ => return false,
    }
    true
}

fn risk_tier_named(value: &str) -> Option<RiskTier> {
    match value.trim().to_ascii_lowercase().as_str() {
        "low" => Some(RiskTier::Low),
        "medium" | "med" => Some(RiskTier::Medium),
        "high" => Some(RiskTier::High),
        "critical" => Some(RiskTier::Critical),
        _ => None,
    }
}

/// Words after a number that mean it is not a count of results.
const NOT_A_COUNT: &[&str] = &[
    "day", "days", "hour", "hours", "minute", "minutes", "second", "seconds", "week", "weeks",
    "month", "months", "year", "years", "percent", "%", "dollars", "usd", "eur", "times",
];

/// How to go back after a save that replaced a contract.
const UNDO_A_REPLACED_CONTRACT: &str = "This tool cannot take back most saves. The earlier contract is in contract_before in the answer to the save. Saving it again works only when nothing but `agent_type`, `source_repo`, `owner_team` or `safe_retry_tools` changed. Taking away a limit, a rule or a section that this save added is loosening, which this tool refuses: a person has to do it in the dashboard under Agents (Fleet on a hub).";

/// Said wherever a preview hands out a token: what the token does and does not prove.
const TOKEN_NOT_PREVIEW: &str = "The server checks the token. It cannot check that you showed the preview to the person: that part is up to you.";

/// How long the companion gets to answer a health check.
const HEALTH_TIMEOUT_SECS: u64 = 5;

/// Why the companion's health could not be read.
#[derive(Debug, Clone, PartialEq, Eq)]
enum NoAnswer {
    /// Nothing is listening at the address.
    NotRunning,
    /// Something took the connection and did not answer in time.
    TooSlow,
    /// Something answered, and not the way a working FailureMode does. Holds what it did.
    AnsweredWithError(String),
    /// Something answered the health check well, and its answer is not FailureMode's.
    SomethingElse,
}

/// True when a health answer has what FailureMode's `/healthz` is documented to give: the
/// status, a mode of `local` or `server`, whether a key is needed, whether sync is on, the
/// queue figures, and a version written as numbers with dots. Only fields every released
/// version sends are asked for, so an older FailureMode is not taken for something else. A
/// hub tells its version only to a caller with a key, so there an empty version passes. This
/// tells FailureMode from another program that happens to answer `/healthz`. It cannot tell
/// it from a program made to copy the whole answer.
fn is_failuremode_health(body: &Value) -> bool {
    let text = |key: &str| body.get(key).and_then(Value::as_str);
    let flag = |key: &str| body.get(key).and_then(Value::as_bool);
    let Some(version) = text("version") else {
        return false;
    };
    let numbered = {
        let mut parts = version.split('.');
        let digits = |part: Option<&str>| {
            part.is_some_and(|part| !part.is_empty() && part.chars().all(|c| c.is_ascii_digit()))
        };
        digits(parts.next()) && digits(parts.next()) && parts.next().is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit()))
    };
    let Some(auth_required) = flag("auth_required") else {
        return false;
    };
    text("status") == Some("ok")
        && matches!(text("mode"), Some("local" | "server"))
        && (numbered || (version.is_empty() && auth_required))
        && flag("sync_enabled").is_some()
        && body.get("ingest_queue").is_some_and(Value::is_object)
}

impl NoAnswer {
    fn from_send(err: &reqwest::Error) -> Self {
        if err.is_timeout() {
            NoAnswer::TooSlow
        } else if err.is_connect() {
            NoAnswer::NotRunning
        } else {
            NoAnswer::AnsweredWithError("it closed the connection without an answer".to_string())
        }
    }
}

/// The audit entry written before `connect_agent` touches the settings file.
pub const CONNECT_STARTED: &str = "agent.connect_started";
/// The audit entry written when that change did not end with the planned file in place.
pub const CONNECT_ENDED_BADLY: &str = "agent.connect_failed";

/// How to go back after an agent's first contract was saved. There is no earlier one.
const UNDO_A_FIRST_CONTRACT: &str = "These tools cannot delete a saved contract, and this is the agent's first, so there is no earlier one to go back to. A person can delete it in the dashboard under Agents (Fleet on a hub); the agent's runs are kept. It can also be changed later: added to and tightened with this tool, or edited in any way by a person in the dashboard.";

/// Words that ask for every page of a list to be read.
const EVERY_PAGE_WORDS: &[&str] = &["every page", "all pages", "each page", "all the pages"];

/// Words that say an empty answer is never right.
const NEVER_EMPTY_WORDS: &[&str] = &[
    "never return nothing",
    "never returns nothing",
    "never empty",
    "never be empty",
    "must not be empty",
    "never return an empty",
    "never return zero",
    "empty answer is a failure",
    "empty result is a failure",
];

/// Words that name a tool every run has to call. The tool itself is written in backticks.
const MUST_CALL_WORDS: &[&str] = &["must call", "always call", "has to call", "must use", "always use"];

/// The limit in the contract that already covers a rule written in words, when one does.
/// The limit is what gets checked on every run. The words are not.
fn limit_covering(rule: &str, contract: &MissionContract) -> Option<&'static str> {
    let lower = rule.to_ascii_lowercase();
    let invariants = &contract.invariants;
    let says = |words: &[&str]| words.iter().any(|phrase| lower.contains(phrase));
    if says(EVERY_PAGE_WORDS) && invariants.require_pagination_exhaustion {
        return Some("require_pagination_exhaustion");
    }
    if says(NEVER_EMPTY_WORDS) && invariants.disallow_zero_results {
        return Some("disallow_zero_results");
    }
    if says(MUST_CALL_WORDS) {
        let named = backticked(rule);
        if !named.is_empty() && named.iter().all(|tool| invariants.required_tools.contains(tool)) {
            return Some("required_tools");
        }
    }
    None
}

/// Sets the limits a plain sentence states outright. Each one is listed with the words it
/// came from, so the person can check it before anything is saved.
fn limits_from_words(draft: &mut Draft, parts: &[String]) {
    for sentence in parts.iter().flat_map(|part| sentences_of(part)) {
        let sentence = sentence.as_str();
        let lower = sentence.to_ascii_lowercase();

        if EVERY_PAGE_WORDS.iter().any(|phrase| lower.contains(phrase))
            && !draft.contract.invariants.require_pagination_exhaustion
        {
            draft.contract.invariants.require_pagination_exhaustion = true;
            draft.fill("invariants.require_pagination_exhaustion", json!(true), sentence);
        }

        if NEVER_EMPTY_WORDS.iter().any(|phrase| lower.contains(phrase))
            && !draft.contract.invariants.disallow_zero_results
        {
            draft.contract.invariants.disallow_zero_results = true;
            draft.fill("invariants.disallow_zero_results", json!(true), sentence);
        }

        if draft.contract.invariants.min_output_count.is_none() {
            if let Some(count) = count_after(&lower, &["at least", "no fewer than", "no less than", "minimum of"]) {
                draft.contract.invariants.min_output_count = Some(count);
                draft.fill("invariants.min_output_count", json!(count), sentence);
            }
        }
        if draft.contract.invariants.max_output_count.is_none() {
            if let Some(count) = count_after(&lower, &["at most", "no more than", "maximum of"]) {
                draft.contract.invariants.max_output_count = Some(count);
                draft.fill("invariants.max_output_count", json!(count), sentence);
            }
        }

        if MUST_CALL_WORDS.iter().any(|phrase| lower.contains(phrase)) {
            for tool in backticked(sentence) {
                if !draft.contract.invariants.required_tools.contains(&tool) {
                    draft.contract.invariants.required_tools.push(tool.clone());
                    draft.fill("invariants.required_tools", json!(tool), sentence);
                }
            }
        }

        if !draft.risk_stated {
            for (phrase, tier) in [
                ("critical risk", RiskTier::Critical),
                ("risk is critical", RiskTier::Critical),
                ("high risk", RiskTier::High),
                ("risk is high", RiskTier::High),
                ("medium risk", RiskTier::Medium),
                ("risk is medium", RiskTier::Medium),
                ("low risk", RiskTier::Low),
                ("risk is low", RiskTier::Low),
            ] {
                if lower.contains(phrase) {
                    draft.contract.risk_tier = tier;
                    draft.risk_stated = true;
                    draft.fill("risk_tier", json!(tier), sentence);
                    break;
                }
            }
        }
    }
}

/// The whole number right after one of `phrases`, unless the next word shows it counts
/// something other than results (days, percent, money).
/// Splits a line into its sentences: at a full stop, question mark or exclamation mark that
/// is followed by a space and a capital letter or a digit. "e.g. this" and "3.5" stay whole.
fn sentences_of(part: &str) -> Vec<String> {
    let chars: Vec<char> = part.chars().collect();
    let mut sentences = Vec::new();
    let mut current = String::new();
    for (at, c) in chars.iter().enumerate() {
        current.push(*c);
        let ends = matches!(c, '.' | '?' | '!')
            && chars.get(at + 1).is_some_and(|next| next.is_whitespace())
            && chars[at + 1..]
                .iter()
                .find(|next| !next.is_whitespace())
                .is_some_and(|next| next.is_uppercase() || next.is_ascii_digit());
        if ends {
            sentences.push(current.trim().to_string());
            current.clear();
        }
    }
    if !current.trim().is_empty() {
        sentences.push(current.trim().to_string());
    }
    sentences
}

fn count_after(lower: &str, phrases: &[&str]) -> Option<u64> {
    for phrase in phrases {
        let Some(at) = lower.find(phrase) else {
            continue;
        };
        let rest = lower[at + phrase.len()..].trim_start();
        if rest.starts_with('$') {
            continue;
        }
        let digits: String = rest
            .chars()
            .take_while(|c| c.is_ascii_digit() || *c == ',')
            .filter(char::is_ascii_digit)
            .collect();
        let Ok(count) = digits.parse::<u64>() else {
            continue;
        };
        let after = rest
            .trim_start_matches(|c: char| c.is_ascii_digit() || c == ',')
            .trim_start();
        if after.starts_with('.') && after[1..].starts_with(|c: char| c.is_ascii_digit()) {
            continue;
        }
        let next_word = after
            .split(|c: char| c.is_whitespace() || c == '.' || c == ',')
            .next()
            .unwrap_or_default();
        if NOT_A_COUNT.contains(&next_word) {
            continue;
        }
        return Some(count);
    }
    None
}

/// The pieces of a sentence written between backticks.
fn backticked(sentence: &str) -> Vec<String> {
    sentence
        .split('`')
        .skip(1)
        .step_by(2)
        .map(str::trim)
        .filter(|name| !name.is_empty() && !name.contains(char::is_whitespace))
        .map(str::to_string)
        .collect()
}

/// Says, for every rule a contract writes in words, what will judge it. This is the offline
/// rule checker's own list, so it cannot promise more than the checker does.
pub fn rule_marks(contract: &MissionContract) -> Value {
    const BUILT_IN: &str = "the built-in checker can judge this";
    const NEEDS_MODEL: &str = "needs a model-backed critic";

    let mut rules: Vec<Value> = Vec::new();
    let mut not_rules: Vec<String> = Vec::new();
    for capability in offline_rule_capabilities(&contract.combined_mission_text(), Some(contract)) {
        match capability.offline_check {
            Some(check) => rules.push(json!({
                "rule": capability.rule,
                "judged_by": BUILT_IN,
                "check": check,
            })),
            None if capability.reads_as_rule => match limit_covering(&capability.rule, contract) {
                Some(limit) => rules.push(json!({
                    "rule": capability.rule,
                    "judged_by": BUILT_IN,
                    "check": format!("the limit {limit}"),
                    "note": "Checked on every run as that limit, not from these words. A run can still list the sentence itself as a rule that was not checked. Leave it out of the mission to avoid that.",
                })),
                None => rules.push(json!({
                    "rule": capability.rule,
                    "judged_by": NEEDS_MODEL,
                })),
            },
            None => not_rules.push(capability.rule),
        }
    }

    let invariants = &contract.invariants;
    let mut limits: Vec<String> = Vec::new();
    if let Some(count) = invariants.min_output_count {
        limits.push(format!("at least {count} items (min_output_count)"));
    }
    if let Some(count) = invariants.max_output_count {
        limits.push(format!("at most {count} items (max_output_count)"));
    }
    for tool in &invariants.required_tools {
        limits.push(format!("must call {tool} (required_tools)"));
    }
    if invariants.require_pagination_exhaustion {
        limits.push("must read every page (require_pagination_exhaustion)".to_string());
    }
    if invariants.disallow_zero_results {
        limits.push("an empty answer is a failure (disallow_zero_results)".to_string());
    }

    json!({
        "rules": rules,
        "limits_checked_on_every_run": limits,
        "not_read_as_rules": not_rules,
        "how_rules_are_judged": format!(
            "The built-in checker judges a rule against the items in the answer: a structured answer, or a list or table written in a text answer such as a Claude Code closing message. When it cannot read the items, or they do not give the value a rule needs, the rule is shown as not checked, with the reason. {} Text under not_read_as_rules is not treated as a rule at all. The limits are checked on every run of every kind.",
            when_a_model_judges(&contract.critic_policy)
        ),
    })
}

/// When a rule that needs a model-backed critic is judged, under a contract's critic policy.
/// The model is asked only on the runs the policy sends it (`MissionContract::should_run_critic`).
fn when_a_model_judges(policy: &CriticPolicy) -> &'static str {
    match policy {
        CriticPolicy::OnFlagOnly => "A rule marked as needing a model-backed critic is judged only when two things are true. FailureMode runs with one (--critic anthropic, --critic gemini or --critic openai). And the run was already flagged by the built-in checks, because this contract's critic_policy is on_flag_only. On a run that was not flagged, these rules stay not checked. To have the model judge them on every run, set critic_policy to always. That is one model call per run.",
        CriticPolicy::Always => "A rule marked as needing a model-backed critic is judged only when FailureMode runs with one (--critic anthropic, --critic gemini or --critic openai). This contract's critic_policy is always, so the model then reads every run. That is one model call per run.",
        CriticPolicy::SamplePct { .. } => "A rule marked as needing a model-backed critic is judged only when FailureMode runs with one (--critic anthropic, --critic gemini or --critic openai). This contract's critic_policy is sample_pct, so the model reads the runs the built-in checks flagged and a sample of the rest. On any other run, these rules stay not checked.",
        CriticPolicy::Never => "A rule marked as needing a model-backed critic is never judged under this contract, because its critic_policy is never. No model reads its runs, even when FailureMode runs with one.",
    }
}

/// What a caught sample shows, and what it does not.
pub const WHAT_A_SAMPLE_PROVES: &str = "This shows that this FailureMode judges a hidden failure correctly. It does not show that runs from your own agent are arriving: for that, call setup_status and look at the last run seen from each connected agent.";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unreadable_file_after_the_write_is_reported_as_unreadable() {
        let setup = context(Duration::minutes(5));
        let err = anyhow::Error::from(ApplyFailure::UnreadableAfterWrite(
            "Permission denied (os error 13)".to_string(),
        ));
        let words = setup.connect_failed("~/.claude/settings.json", &err);
        assert!(!words.contains("something else changed the file"), "{words}");
        assert!(
            words.starts_with("FailureMode wrote the hooks to ~/.claude/settings.json, then could not read the file back to check it (Permission denied (os error 13))."),
            "{words}"
        );
        let changed = setup.connect_failed(
            "~/.claude/settings.json",
            &anyhow::Error::from(ApplyFailure::ChangedAfterWrite),
        );
        assert!(changed.contains("something else changed the file"), "{changed}");
    }

    fn context(lifetime: Duration) -> SetupContext {
        SetupContext::new(
            "http://user:hunter2@127.0.0.1:4731/some/path?token=abc",
            None,
            Locations::under_home(Path::new("/Users/you")),
            "/Users/you/.local/bin/failuremode",
        )
        .with_token_lifetime(lifetime)
    }

    #[test]
    fn a_token_works_once_for_its_own_tool_and_only_while_it_is_fresh() {
        let setup = context(Duration::minutes(5));
        let token = setup.issue_token("save_contract", "change".into(), "state".into());
        assert_eq!(token.len(), 32, "a random token, not a guessable one");
        assert_ne!(token, setup.issue_token("save_contract", "change".into(), "state".into()));

        let pending = setup.redeem("save_contract", &format!("  {token} ")).expect("first use");
        assert_eq!((pending.change.as_str(), pending.state.as_str()), ("change", "state"));
        let again = setup.redeem("save_contract", &token).unwrap_err();
        assert!(again.contains("already used. A token works once."), "{again}");

        // A token for one tool is burned by a try with another, and does not work there.
        let token = setup.issue_token("connect_agent", "c".into(), "s".into());
        let wrong = setup.redeem("prove_it_works", &token).unwrap_err();
        assert!(wrong.contains("for a different change"), "{wrong}");
        assert!(setup.redeem("connect_agent", &token).unwrap_err().contains("already used"));

        for (token, words) in [("", "confirm_token is empty"), ("   ", "confirm_token is empty"), ("abc", "not one this tool server gave out")] {
            let refusal = setup.redeem("connect_agent", token).unwrap_err();
            assert!(refusal.starts_with("Refused: "), "{refusal}");
            assert!(refusal.contains(words), "{refusal}");
            assert!(refusal.ends_with(NOTHING_CHANGED), "{refusal}");
        }

        let stale = context(Duration::zero());
        let token = stale.issue_token("connect_agent", "c".into(), "s".into());
        let expired = stale.redeem("connect_agent", &token).unwrap_err();
        assert!(expired.contains("has expired. A preview is good for 5 minutes."), "{expired}");
        assert!(stale.redeem("connect_agent", &token).unwrap_err().contains("already used"));
    }

    #[test]
    fn a_fingerprint_changes_with_any_part_and_with_where_the_parts_divide() {
        assert_eq!(fingerprint(&["a", "bc"]), fingerprint(&["a", "bc"]));
        assert_ne!(fingerprint(&["a", "bc"]), fingerprint(&["ab", "c"]));
        assert_ne!(fingerprint(&["a", "bc"]), fingerprint(&["a", "bd"]));
        assert_eq!(fingerprint_bytes(None), "no-file");
        assert_ne!(fingerprint_bytes(Some(b"")), fingerprint_bytes(None));
        assert_ne!(fingerprint_bytes(Some(b"{}")), fingerprint_bytes(Some(b"{} ")));
    }

    #[test]
    fn words_for_an_assistant_never_carry_the_home_folder_a_secret_or_a_password_in_the_address() {
        let setup = context(Duration::minutes(5));
        assert_eq!(setup.address(), "http://127.0.0.1:4731");
        for why in [
            NoAnswer::NotRunning,
            NoAnswer::TooSlow,
            NoAnswer::AnsweredWithError("HTTP 500".to_string()),
        ] {
            assert!(!setup.no_answer_words(&why).contains("hunter2"));
            assert!(!setup.no_answer_words(&why).contains("token=abc"));
        }

        let text = setup.safe_text(
            "/Users/you/.claude/settings.json holds sk-ant-api03-AbCdEfGhIjKlMnOpQrStUvWxYz0123456789abcdefghij",
        );
        assert!(text.starts_with("~/.claude/settings.json holds "), "{text}");
        assert!(!text.contains("AbCdEfGhIjKlMnOpQrStUvWxYz"), "{text}");
    }

    #[test]
    fn a_line_difference_marks_what_was_added_and_removed_and_skips_the_rest() {
        let before = "a\nb\nc\nd\ne\nf\ng\n";
        let after = "a\nb\nc\nD\ne\nf\ng\nh\n";
        assert_eq!(
            line_difference(before, after, 1),
            "  ...\n  c\n- d\n+ D\n  e\n  ...\n  g\n+ h\n"
        );
        assert_eq!(line_difference(before, before, 2), "(no difference)");
        assert_eq!(line_difference("", "x\ny\n", 2), "+ x\n+ y\n");
        assert_eq!(line_difference("x\ny\n", "", 2), "- x\n- y\n");
        // With no context, only the changed lines and the gaps between them.
        assert_eq!(line_difference(before, after, 0), "  ...\n- d\n+ D\n  ...\n+ h\n");
    }

    #[test]
    fn a_name_is_made_safe_for_an_address() {
        assert_eq!(url_segment("lead-agent_v2.1~x"), "lead-agent_v2.1~x");
        assert_eq!(url_segment("a b/c?d=e&f#g"), "a%20b%2Fc%3Fd%3De%26f%23g");
        assert_eq!(url_segment("caf\u{e9}"), "caf%C3%A9");
        assert_eq!(url_segment("../../v1/keys"), "..%2F..%2Fv1%2Fkeys");
    }

    #[test]
    fn a_count_is_read_only_when_it_counts_results() {
        let at_least = &["at least", "no fewer than"];
        assert_eq!(count_after("return at least 10 accounts.", at_least), Some(10));
        assert_eq!(count_after("no fewer than 1,200 rows", at_least), Some(1200));
        assert_eq!(count_after("wait at least 30 days before chasing", at_least), None);
        assert_eq!(count_after("deals of at least $500", at_least), None);
        assert_eq!(count_after("at least 3.5 stars", at_least), None);
        assert_eq!(count_after("at least some accounts", at_least), None);
        assert_eq!(count_after("return every account", at_least), None);
    }

    #[test]
    fn a_line_is_split_into_sentences_without_breaking_numbers_or_short_forms() {
        assert_eq!(
            sentences_of("Find leads. US only! Is it done? Yes."),
            ["Find leads.", "US only!", "Is it done?", "Yes."]
        );
        assert_eq!(
            sentences_of("Score above 3.5 only, e.g. top accounts."),
            ["Score above 3.5 only, e.g. top accounts."]
        );
        assert_eq!(sentences_of("At most 200 invoices"), ["At most 200 invoices"]);
        assert!(sentences_of("   ").is_empty());
    }

    #[test]
    fn a_pasted_contract_that_is_not_one_is_refused_with_the_reason() {
        let err = draft_from_words("{\"agent_id\": 7}").err().expect("refused");
        assert!(
            err.starts_with("The pasted contract is not in the shape FailureMode stores: "),
            "{err}"
        );
        assert!(err.contains("expected a string"), "{err}");
    }

    #[test]
    fn the_companion_kind_follows_its_health_report() {
        assert_eq!(companion_kind(&json!({ "mode": "server" })), "hub");
        assert_eq!(companion_kind(&json!({ "mode": "local" })), "personal");
        assert_eq!(companion_kind(&json!({ "mode": "local", "sync_enabled": true })), "team");
        assert_eq!(companion_kind(&json!({ "mode": "local", "auth_required": true })), "team");
    }
}
