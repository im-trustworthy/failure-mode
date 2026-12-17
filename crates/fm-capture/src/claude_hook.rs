use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result};
use chrono::{DateTime, SubsecRound, Utc};
use fm_core::{
    tool_result_item_count, RedactionSummary, RunStatus, Span, SpanError, SpanKind, SpanStatus,
    UnredactedRun, CLOSING_MESSAGE_ATTR, LOCAL_WORKSPACE_TOOL_ATTR, OUTPUT_COUNT_FROM_LAST_TOOL_RESULT,
    OUTPUT_COUNT_SOURCE_ATTR, RUN_SIZE_BUDGET_BYTES,
};
use fm_redact::Redactor;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use uuid::Uuid;

use crate::emitter::{inspect_tool_payload, CaptureConfig, CaptureEmitter, EmitFailure};

/// Normalized Claude Code hook event payload received on `stdin`.
///
/// Claude Code sends snake_case (`tool_name`). Grok sends the same events in
/// camelCase (`toolName`, `hookEventName`). Both shapes land in these fields.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct ClaudeHookPayload {
    #[serde(default, alias = "sessionId")]
    pub session_id: Option<String>,
    #[serde(default, alias = "hookEventName")]
    pub hook_event_name: Option<String>,
    #[serde(default, alias = "toolName")]
    pub tool_name: Option<String>,
    #[serde(default, alias = "toolInput")]
    pub tool_input: Option<Value>,
    #[serde(default, alias = "toolResponse", alias = "toolOutput")]
    pub tool_response: Option<Value>,
    /// The same result under the names other agents and older builds use. Kept as separate
    /// fields so a payload that carries two of them still parses.
    #[serde(default)]
    pub tool_output: Option<Value>,
    #[serde(default, alias = "toolResult")]
    pub tool_result: Option<Value>,
    #[serde(default)]
    pub error: Option<Value>,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default, alias = "stopHookActive")]
    pub stop_hook_active: Option<bool>,
    /// The agent's closing message, sent with `Stop` and `SubagentStop`.
    #[serde(default, alias = "lastAssistantMessage")]
    pub last_assistant_message: Option<String>,
}

/// Claude Code's own workspace tools. A failed shell command, a missing file, or a capped
/// file listing from one of these is something the agent reads and works around, so the
/// span is marked and the Tier-1 checks do not count it as a hidden failure. MCP tools
/// (`mcp__*`), web fetches, and any tool not named here stay fully inspected.
const LOCAL_WORKSPACE_TOOLS: &[&str] = &[
    "Bash",
    "BashOutput",
    "KillShell",
    "Read",
    "Edit",
    "MultiEdit",
    "Write",
    "NotebookEdit",
    "Glob",
    "Grep",
    "LS",
    "TodoWrite",
    "Task",
    "Agent",
];

fn is_local_workspace_tool(tool_name: &str) -> bool {
    LOCAL_WORKSPACE_TOOLS.contains(&tool_name)
}

/// Edge-scrubbed span record buffered locally per Claude session until `Stop` fires.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct BufferedSessionSpan {
    span: Span,
    output_item_count: Option<u64>,
    /// What the edge scrub removed from this one span. The span is already clean when the
    /// run is put together at `Stop`, so without this the count would be lost.
    #[serde(default)]
    secrets_scrubbed: u32,
    #[serde(default)]
    scrub_categories: Vec<String>,
    /// Images and other binary payloads the edge scrub replaced by a note in this span, and
    /// their size in bytes.
    #[serde(default)]
    binary_not_stored: u32,
    #[serde(default)]
    binary_bytes_not_stored: u64,
}

/// The folders and files the hook works in. Everything sits under one data folder
/// (`~/.failuremode` by default) so a test can point the hook at a scratch folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookPaths {
    /// One `<session_id>.jsonl` buffer per agent session that has not finished yet.
    pub sessions_dir: PathBuf,
    /// Finished, already scrubbed runs the server did not take, waiting for another try.
    pub undelivered_dir: PathBuf,
    /// The delivery record read by `failuremode status` and `failuremode doctor`.
    pub status_file: PathBuf,
}

impl HookPaths {
    /// The standard layout inside a FailureMode data folder.
    pub fn under(data_dir: &Path) -> Self {
        Self {
            sessions_dir: data_dir.join("sessions"),
            undelivered_dir: data_dir.join("undelivered"),
            status_file: data_dir.join("hook-status.json"),
        }
    }

    /// The layout under `$HOME/.failuremode`.
    pub fn for_home() -> Self {
        Self::under(&default_data_dir())
    }

    fn beside_sessions(sessions_dir: &Path) -> Self {
        Self {
            sessions_dir: sessions_dir.to_path_buf(),
            undelivered_dir: sessions_dir.join("undelivered"),
            status_file: sessions_dir.join("hook-status.json"),
        }
    }
}

/// Processes a single Claude Code hook event JSON string (fail-open).
///
/// - `PostToolUse` / `PostToolUseFailure`: scrubs the tool span at the capture edge and appends
///   it to `~/.failuremode/sessions/<session_id>.jsonl`.
/// - `Stop`: drains the session's buffered spans, constructs an `UnredactedRun` whose final
///   output is the agent's closing message (`last_assistant_message`), scrubs and POSTs it
///   to FailureMode with a short timeout, and removes the temporary session file. A run the
///   server does not take is kept in `~/.failuremode/undelivered/` and counted in
///   `~/.failuremode/hook-status.json`; the next `Stop` that gets through sends it again.
///
/// `sessions_dir` moves the session buffers, and with them the undelivered runs and the
/// delivery record, into a folder of the caller's choice.
pub async fn process_claude_hook_event(
    raw_json: &str,
    event_override: Option<&str>,
    config: CaptureConfig,
    sessions_dir: Option<&Path>,
) -> Result<bool> {
    let paths = sessions_dir
        .map(HookPaths::beside_sessions)
        .unwrap_or_else(HookPaths::for_home);
    process_claude_hook_event_at(raw_json, event_override, config, &paths).await
}

/// [`process_claude_hook_event`] with every working path given by the caller.
pub async fn process_claude_hook_event_at(
    raw_json: &str,
    event_override: Option<&str>,
    config: CaptureConfig,
    paths: &HookPaths,
) -> Result<bool> {
    let trimmed = raw_json.trim();
    if trimmed.is_empty() {
        return Ok(false);
    }

    let payload: ClaudeHookPayload = match serde_json::from_str(trimmed) {
        Ok(p) => p,
        Err(err) => {
            tracing::debug!(error = %err, "Ignoring unparseable Claude hook payload (fail-open)");
            return Ok(false);
        }
    };

    let event_name = event_override
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or(payload.hook_event_name.as_deref())
        .unwrap_or("PostToolUse");

    let normalized_event = event_name.to_ascii_lowercase().replace(['-', '_'], "");
    let session_key = sanitize_session_id(payload.session_id.as_deref().unwrap_or("default"));
    let dir = paths.sessions_dir.clone();

    let emitter = CaptureEmitter::new(config.clone());

    match normalized_event.as_str() {
        "stop" | "subagentstop" => {
            let session_file = dir.join(format!("{session_key}.jsonl"));
            let buffered = read_and_remove_session_spans(&session_file);
            if buffered.is_empty() {
                // Nothing new to send. Runs kept from an earlier outage still get their turn.
                retry_undelivered(&emitter, paths).await;
                return Ok(false);
            }

            let started_at = buffered
                .iter()
                .map(|b| b.span.started_at)
                .min()
                .unwrap_or_else(Utc::now);
            let ended_at = Utc::now();
            // The answer to judge is what the agent told the user. Agents that do not send
            // a closing message fall back to the last tool output, as before, and the run
            // says so, because a tool's output is not the agent's own words.
            let closing_message = payload
                .last_assistant_message
                .as_deref()
                .map(str::trim)
                .filter(|msg| !msg.is_empty())
                .map(|msg| Value::String(msg.to_string()));
            let closing_message_captured = closing_message.is_some();
            let final_output = closing_message
                .or_else(|| buffered.iter().rev().find_map(|b| b.span.output.clone()))
                .unwrap_or(Value::Null);
            let output_item_count = buffered.iter().rev().find_map(|b| b.output_item_count);
            let mut buffered_scrub = RedactionSummary::default();
            for record in &buffered {
                buffered_scrub.merge(RedactionSummary {
                    secrets_scrubbed: record.secrets_scrubbed,
                    categories: record.scrub_categories.clone(),
                    stages: Vec::new(),
                    binary_not_stored: record.binary_not_stored,
                    binary_bytes_not_stored: record.binary_bytes_not_stored,
                });
            }
            let spans: Vec<Span> = buffered.into_iter().map(|b| b.span).collect();

            let mut run_attrs = Map::new();
            run_attrs.insert(
                "capture.adapter".to_string(),
                Value::String("claude_hook".to_string()),
            );
            run_attrs.insert("claude.session_id".to_string(), Value::String(session_key));
            if let Some(cwd) = payload.cwd {
                run_attrs.insert("claude.cwd".to_string(), Value::String(cwd));
            }
            run_attrs.insert(
                CLOSING_MESSAGE_ATTR.to_string(),
                Value::String(
                    if closing_message_captured {
                        "captured"
                    } else {
                        "tool_output_fallback"
                    }
                    .to_string(),
                ),
            );

            if output_item_count.is_some() {
                run_attrs.insert(
                    OUTPUT_COUNT_SOURCE_ATTR.to_string(),
                    Value::String(OUTPUT_COUNT_FROM_LAST_TOOL_RESULT.to_string()),
                );
            }

            let run = UnredactedRun {
                id: Uuid::new_v4(),
                identity: config.build_identity(None),
                started_at,
                ended_at,
                status: RunStatus::Ok,
                spans,
                final_output,
                output_item_count,
                token_count: None,
                mission_override: None,
                attributes: run_attrs,
            };

            // Each tool result was scrubbed when its hook fired and buffered clean, so the
            // scrub that runs now finds nothing left to remove. The counts kept with each
            // buffered span are added back here.
            let mut prepared = emitter.prepare_scrubbed(run);
            prepared.add_edge_counts(buffered_scrub);
            match emitter.send_prepared(&mut prepared).await {
                Ok(()) => {
                    update_hook_status(paths, |status| {
                        status.last_delivered_at = Some(now_to_the_second());
                    });
                    retry_undelivered(&emitter, paths).await;
                    Ok(true)
                }
                Err(failure) => {
                    keep_undelivered(paths, &prepared.wire_json, &failure);
                    Ok(false)
                }
            }
        }
        _ => {
            let is_failure = normalized_event.contains("failure") || payload.error.is_some();
            let now = Utc::now();
            let tool_name = payload
                .tool_name
                .clone()
                .unwrap_or_else(|| "claude_tool".to_string());

            let mut span_attrs = Map::new();
            span_attrs.insert(
                "capture.source".to_string(),
                Value::String("claude_hook".to_string()),
            );
            span_attrs.insert("gen_ai.tool.name".to_string(), Value::String(tool_name.clone()));
            if is_local_workspace_tool(&tool_name) {
                span_attrs.insert(LOCAL_WORKSPACE_TOOL_ATTR.to_string(), Value::Bool(true));
            }

            let raw_output = payload
                .tool_response
                .clone()
                .or_else(|| payload.tool_output.clone())
                .or_else(|| payload.tool_result.clone())
                .or_else(|| payload.error.clone())
                .unwrap_or(Value::Null);
            let (http_status, listed_count) = inspect_tool_payload(&raw_output, &mut span_attrs);
            // Count the list a result carries whatever its key is called, and whether or not
            // it arrived inside an MCP content envelope. The agent's own workspace tools
            // (a file listing, a search) are not the output of the task, so they do not count.
            let item_count = if is_local_workspace_tool(&tool_name) {
                None
            } else {
                tool_result_item_count(&raw_output).or(listed_count)
            };
            let is_http_err = http_status.map(|c| c >= 400).unwrap_or(false);

            let (status, error) = if is_failure || is_http_err {
                let err_msg = payload
                    .error
                    .as_ref()
                    .map(|e| match e {
                        Value::String(s) => s.clone(),
                        other => other.to_string(),
                    })
                    .unwrap_or_else(|| {
                        if let Some(code) = http_status.filter(|&c| c >= 400) {
                            format!("Tool returned HTTP {code}")
                        } else {
                            "Claude tool hook reported failure".to_string()
                        }
                    });
                (
                    SpanStatus::Error,
                    Some(SpanError {
                        message: err_msg,
                        code: is_failure.then(|| "claude_tool_failure".to_string()),
                        http_status,
                    }),
                )
            } else {
                (SpanStatus::Ok, None)
            };

            let raw_span = Span {
                id: Uuid::new_v4().simple().to_string(),
                parent_id: None,
                name: format!("tool.{tool_name}"),
                kind: SpanKind::Tool,
                started_at: now,
                ended_at: now,
                status,
                input: payload.tool_input,
                output: Some(raw_output),
                attributes: span_attrs,
                error,
            };

            // Security invariant: scrub the span at the capture edge BEFORE writing to temp disk!
            let redactor = Redactor::with_stage("edge");
            let temp_run = UnredactedRun {
                id: Uuid::new_v4(),
                identity: config.build_identity(None),
                started_at: now,
                ended_at: now,
                status: RunStatus::Ok,
                spans: vec![raw_span],
                final_output: Value::Null,
                output_item_count: item_count,
                token_count: None,
                mission_override: None,
                attributes: Map::new(),
            };
            let scrubbed = redactor.scrub(temp_run);
            let scrub_summary = scrubbed.redaction_summary.clone();
            if let Some(scrubbed_span) = scrubbed.spans.into_iter().next() {
                if crate::private_fs::create_private_dir_all(&dir).is_ok() {
                    let session_file = dir.join(format!("{session_key}.jsonl"));
                    let record = BufferedSessionSpan {
                        span: scrubbed_span,
                        output_item_count: item_count,
                        secrets_scrubbed: scrub_summary.secrets_scrubbed,
                        scrub_categories: scrub_summary.categories,
                        binary_not_stored: scrub_summary.binary_not_stored,
                        binary_bytes_not_stored: scrub_summary.binary_bytes_not_stored,
                    };
                    if let Ok(line) = serde_json::to_string(&record) {
                        if let Ok(mut file) =
                            crate::private_fs::open_private_append(&session_file)
                        {
                            let _ = writeln!(file, "{line}");
                        }
                    }
                }
            }

            Ok(true)
        }
    }
}

/// Handles one hook event while capture is paused. Nothing the agent did is written down
/// and nothing is sent.
///
/// A tool event leaves an empty note for its session beside the pause file, so that the
/// `Stop` that ends the run can tell there was a run. That `Stop` throws away anything
/// buffered before the pause began, removes the note and adds one to the tally of runs not
/// recorded. Returns `true` when a run was counted.
pub fn note_hook_event_while_paused(
    raw_json: &str,
    event_override: Option<&str>,
    paths: &HookPaths,
    pause_file: &Path,
) -> bool {
    let payload: ClaudeHookPayload = serde_json::from_str(raw_json.trim()).unwrap_or_default();
    let event_name = event_override
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or(payload.hook_event_name.as_deref())
        .unwrap_or("PostToolUse");
    let normalized_event = event_name.to_ascii_lowercase().replace(['-', '_'], "");
    let session_key = sanitize_session_id(payload.session_id.as_deref().unwrap_or("default"));

    match normalized_event.as_str() {
        "stop" | "subagentstop" => {
            let session_file = paths.sessions_dir.join(format!("{session_key}.jsonl"));
            let had_mark = crate::pause::take_session_mark(pause_file, &session_key);
            let had_buffer = fs::remove_file(&session_file).is_ok();
            if had_mark || had_buffer {
                crate::pause::note_not_recorded(pause_file, 1);
                true
            } else {
                false
            }
        }
        _ => {
            crate::pause::mark_session_active(pause_file, &session_key);
            false
        }
    }
}

fn sanitize_session_id(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(64)
        .collect();
    if cleaned.is_empty() {
        "default".to_string()
    } else {
        cleaned
    }
}

/// `$HOME/.failuremode`: the database, session buffers, logs and the small state files.
pub fn default_data_dir() -> PathBuf {
    match std::env::var("HOME") {
        Ok(home) if !home.trim().is_empty() => {
            PathBuf::from(home.trim_end_matches('/')).join(".failuremode")
        }
        _ => PathBuf::from("./.failuremode"),
    }
}

fn read_and_remove_session_spans(path: &Path) -> Vec<BufferedSessionSpan> {
    let content = match fs::read_to_string(path) {
        Ok(c) => c,
        Err(_) => return Vec::new(),
    };
    let _ = fs::remove_file(path);
    content
        .lines()
        .filter_map(|line| serde_json::from_str::<BufferedSessionSpan>(line).ok())
        .collect()
}

/// A run larger than this is not kept when the server cannot take it. It is the size a run
/// may have when it is sent, so a run that could be sent can always be kept.
const MAX_KEPT_RUN_BYTES: u64 = RUN_SIZE_BUDGET_BYTES as u64;
/// The most runs kept waiting. Past this the oldest go first.
const MAX_KEPT_RUNS: usize = 200;
/// The most disk the waiting runs may use together.
const MAX_KEPT_BYTES: u64 = 50 * 1024 * 1024;
/// A run that has waited this long is given up on.
const MAX_KEPT_AGE: Duration = Duration::from_secs(7 * 24 * 60 * 60);
/// How many waiting runs one hook call sends again, and for how long it keeps trying,
/// so catching up after an outage never holds the agent for long.
const MAX_RETRIES_PER_CALL: usize = 25;
const RETRY_TIME_BUDGET: Duration = Duration::from_secs(1);
/// A claim on a waiting run older than this belongs to a hook that died half way.
const STALE_CLAIM: Duration = Duration::from_secs(60);

/// The hook's delivery record, kept in `hook-status.json` and read by `failuremode status`
/// and `failuremode doctor`. The first five fields are always written. The `dropped` fields
/// appear only once a run has been given up on.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HookStatus {
    /// Finished runs the server has not taken yet. They wait in the undelivered folder.
    #[serde(default)]
    pub undelivered_count: u64,
    /// When the oldest run still waiting failed to send. `null` when nothing is waiting.
    #[serde(default)]
    pub first_undelivered_at: Option<DateTime<Utc>>,
    /// The most recent time a run failed to send. `null` when nothing is waiting.
    #[serde(default)]
    pub last_undelivered_at: Option<DateTime<Utc>>,
    /// Why the most recent attempt failed, in a few plain words. `null` when nothing is waiting.
    #[serde(default)]
    pub last_error: Option<String>,
    /// The most recent time a run reached the server.
    #[serde(default)]
    pub last_delivered_at: Option<DateTime<Utc>>,
    /// Runs given up on for good: the server refused them, they could not be saved, or the
    /// waiting runs went past the limits above.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub dropped_count: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_dropped_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_dropped_reason: Option<String>,
}

fn is_zero(value: &u64) -> bool {
    *value == 0
}

pub(crate) fn now_to_the_second() -> DateTime<Utc> {
    Utc::now().trunc_subsecs(0)
}

/// Reads `hook-status.json`. `Ok(None)` means the hook has not written one yet.
pub fn read_hook_status(path: &Path) -> Result<Option<HookStatus>> {
    let raw = match fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => {
            return Err(err).with_context(|| format!("failed to read '{}'", path.display()))
        }
    };
    let status = serde_json::from_str(&raw)
        .with_context(|| format!("invalid JSON in '{}'", path.display()))?;
    Ok(Some(status))
}

fn write_atomically(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        crate::private_fs::create_private_dir_all(parent)?;
    }
    // The name is different for every call, so two tasks in one process (the proxy sends
    // many runs at once) never write through the same temporary file.
    static WRITES: AtomicU64 = AtomicU64::new(0);
    let mut tmp = path.as_os_str().to_os_string();
    tmp.push(format!(
        ".tmp-{}-{}",
        std::process::id(),
        WRITES.fetch_add(1, Ordering::Relaxed)
    ));
    let tmp = PathBuf::from(tmp);
    crate::private_fs::write_private(&tmp, bytes)?;
    fs::rename(&tmp, path).inspect_err(|_| {
        let _ = fs::remove_file(&tmp);
    })
}

/// Applies `change`, then makes the count match the runs actually waiting on disk.
pub(crate) fn update_hook_status(paths: &HookPaths, change: impl FnOnce(&mut HookStatus)) {
    // One update at a time inside a process: the proxy and the MCP wrappers finish several
    // runs at the same moment, and a lost update would lose a count.
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());
    let _guard = ONE_AT_A_TIME.lock().unwrap_or_else(|poisoned| poisoned.into_inner());

    let mut status = read_hook_status(&paths.status_file)
        .ok()
        .flatten()
        .unwrap_or_default();
    change(&mut status);

    status.undelivered_count = list_waiting(&paths.undelivered_dir).len() as u64;
    if status.undelivered_count == 0 {
        status.first_undelivered_at = None;
        status.last_undelivered_at = None;
        status.last_error = None;
    } else {
        let now = now_to_the_second();
        status.first_undelivered_at.get_or_insert(now);
        status.last_undelivered_at.get_or_insert(now);
    }

    let written = serde_json::to_vec_pretty(&status)
        .map_err(std::io::Error::other)
        .and_then(|mut bytes| {
            bytes.push(b'\n');
            write_atomically(&paths.status_file, &bytes)
        });
    if let Err(err) = written {
        tracing::debug!(error = %err, "Could not write the hook delivery record (fail-open)");
    }
}

fn note_dropped(status: &mut HookStatus, count: u64, reason: &str) {
    if count == 0 {
        return;
    }
    status.dropped_count = status.dropped_count.saturating_add(count);
    status.last_dropped_at = Some(now_to_the_second());
    status.last_dropped_reason = Some(reason.to_string());
}

/// The runs waiting to be sent again, oldest first.
fn list_waiting(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut waiting: Vec<PathBuf> = entries
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .collect();
    waiting.sort();
    waiting
}

/// Saves a run the server did not take and counts it. The payload is the scrubbed wire
/// form, so nothing raw reaches the disk.
pub(crate) fn keep_undelivered(paths: &HookPaths, wire_json: &Value, failure: &EmitFailure) {
    let now = now_to_the_second();
    let saved = if failure.rejected_for_good {
        Err(format!("{} and will not take the run", failure.reason))
    } else {
        save_waiting_run(&paths.undelivered_dir, wire_json, now)
    };
    let (evicted, evicted_reason) = drop_beyond_limits(&paths.undelivered_dir);

    update_hook_status(paths, |status| {
        status.last_undelivered_at = Some(now);
        status.last_error = Some(failure.reason.clone());
        if let Err(why) = &saved {
            note_dropped(status, 1, why);
        }
        note_dropped(status, evicted, evicted_reason);
    });
}

fn save_waiting_run(dir: &Path, wire_json: &Value, now: DateTime<Utc>) -> Result<(), String> {
    let bytes = serde_json::to_vec(wire_json)
        .map_err(|_| "the run could not be written out".to_string())?;
    if bytes.len() as u64 > MAX_KEPT_RUN_BYTES {
        return Err("the run was larger than 8 MB after shortening, too large to keep for later".to_string());
    }
    let id = wire_json
        .get("id")
        .and_then(Value::as_str)
        .map(sanitize_session_id)
        .unwrap_or_else(|| Uuid::new_v4().to_string());
    let name = format!("{}-{id}.json", now.format("%Y%m%dT%H%M%SZ"));
    write_atomically(&dir.join(name), &bytes)
        .map_err(|err| format!("the run could not be saved for later ({err})"))
}

/// Removes the oldest waiting runs until the count, size and age limits hold again.
fn drop_beyond_limits(dir: &Path) -> (u64, &'static str) {
    let waiting = list_waiting(dir);
    let sized: Vec<(PathBuf, u64, Option<SystemTime>)> = waiting
        .into_iter()
        .map(|path| {
            let meta = fs::metadata(&path).ok();
            let len = meta.as_ref().map(|m| m.len()).unwrap_or(0);
            let modified = meta.and_then(|m| m.modified().ok());
            (path, len, modified)
        })
        .collect();

    let mut count = sized.len();
    let mut total: u64 = sized.iter().map(|(_, len, _)| *len).sum();
    let oldest_allowed = SystemTime::now().checked_sub(MAX_KEPT_AGE);
    let mut dropped = 0;
    let mut reason = "";

    for (path, len, modified) in sized {
        let too_old = matches!((modified, oldest_allowed), (Some(m), Some(limit)) if m < limit);
        let why = if too_old {
            "the run waited more than 7 days for the server"
        } else if count > MAX_KEPT_RUNS {
            "more than 200 runs were waiting for the server"
        } else if total > MAX_KEPT_BYTES {
            "the waiting runs went past 50 MB"
        } else {
            break;
        };
        if fs::remove_file(&path).is_ok() {
            dropped += 1;
            reason = why;
        }
        count -= 1;
        total = total.saturating_sub(len);
    }
    (dropped, reason)
}

fn claim_path(run_file: &Path) -> PathBuf {
    let mut claim = run_file.as_os_str().to_os_string();
    claim.push(".lock");
    PathBuf::from(claim)
}

/// Marks a waiting run as being sent by this process, so two hooks that finish at the same
/// moment do not send it twice. Returns `false` when another hook holds it.
fn claim_waiting_run(run_file: &Path) -> bool {
    let claim = claim_path(run_file);
    let take = || OpenOptions::new().write(true).create_new(true).open(&claim).is_ok();
    if take() {
        return true;
    }
    let abandoned = fs::metadata(&claim)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|modified| modified.elapsed().ok())
        .is_some_and(|age| age > STALE_CLAIM);
    abandoned && fs::remove_file(&claim).is_ok() && take()
}

/// Sends the runs kept from an earlier outage again. Called only after the server has just
/// answered, or at a `Stop` with nothing new, and bounded so the agent is never held up.
pub(crate) async fn retry_undelivered(emitter: &CaptureEmitter, paths: &HookPaths) {
    let limits = WaitingRunLimits {
        most_runs: MAX_RETRIES_PER_CALL,
        longest: Some(RETRY_TIME_BUDGET),
        stop_at_first_failure: true,
    };
    deliver_waiting_runs(paths, limits, || true, |payload| async move {
        emitter.send_wire_json(payload).await
    })
    .await;
}

/// How far one pass over the waiting runs goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WaitingRunLimits {
    /// The most runs one pass takes.
    pub most_runs: usize,
    /// Stop taking more once the pass has run this long. `None` is no limit.
    pub longest: Option<Duration>,
    /// Stop at the first run that could not be delivered this time. Right for a sender whose
    /// server did not answer: the runs behind it would fail the same way.
    pub stop_at_first_failure: bool,
}

/// What one pass over the waiting runs did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WaitingRunPass {
    /// Runs handed over and removed from the folder.
    pub delivered: u64,
    /// Runs refused for good, removed and counted as given up on.
    pub given_up: u64,
    /// Runs that could not be handed over this time and are still waiting.
    pub failed: u64,
    /// Why the most recent of those failed.
    pub last_failure: Option<String>,
}

/// Hands every waiting run to `deliver`, oldest first, and keeps the delivery record in step.
///
/// This is the one way a waiting run leaves the folder, for the hook, the wrappers, the
/// proxy and the companion alike. Each run is claimed first (a `<name>.lock` file that only
/// one process can create), so two of them working at the same moment never hand over the
/// same run. A run is removed only after `deliver` said it was taken or refused for good.
///
/// `go_on` is asked before each run. When it says no, the pass ends there and the runs
/// left are not touched.
pub async fn deliver_waiting_runs<Deliver, Delivery>(
    paths: &HookPaths,
    limits: WaitingRunLimits,
    go_on: impl Fn() -> bool,
    mut deliver: Deliver,
) -> WaitingRunPass
where
    Deliver: FnMut(Value) -> Delivery,
    Delivery: std::future::Future<Output = Result<(), EmitFailure>>,
{
    let mut pass = WaitingRunPass::default();
    let waiting = list_waiting(&paths.undelivered_dir);
    if waiting.is_empty() {
        let record_is_stale = read_hook_status(&paths.status_file)
            .ok()
            .flatten()
            .is_some_and(|status| status.undelivered_count > 0);
        if record_is_stale {
            update_hook_status(paths, |_| {});
        }
        return pass;
    }

    let started = Instant::now();
    let mut given_up_reason = String::new();
    let mut told_to_stop = false;

    for run_file in waiting.into_iter().take(limits.most_runs) {
        if limits.longest.is_some_and(|longest| started.elapsed() >= longest) {
            break;
        }
        if !go_on() {
            told_to_stop = true;
            break;
        }
        if !claim_waiting_run(&run_file) {
            continue;
        }
        let claim = claim_path(&run_file);

        let bytes = match fs::read(&run_file) {
            Ok(bytes) => bytes,
            Err(_) => {
                // Someone else delivered it between our listing and our claim.
                let _ = fs::remove_file(&claim);
                continue;
            }
        };
        let outcome = match serde_json::from_slice::<Value>(&bytes) {
            Ok(payload) => deliver(payload).await,
            Err(_) => Err(EmitFailure {
                reason: "the saved run could not be read back".to_string(),
                rejected_for_good: true,
                too_large: false,
            }),
        };

        let keep_going = match outcome {
            Ok(()) => {
                let _ = fs::remove_file(&run_file);
                pass.delivered += 1;
                true
            }
            Err(failure) if failure.rejected_for_good => {
                let _ = fs::remove_file(&run_file);
                pass.given_up += 1;
                given_up_reason = failure.reason;
                true
            }
            Err(failure) => {
                pass.failed += 1;
                pass.last_failure = Some(failure.reason);
                !limits.stop_at_first_failure
            }
        };
        let _ = fs::remove_file(&claim);
        if !keep_going {
            break;
        }
    }

    // Told to stop before anything was taken: nothing changed, so nothing is written.
    if told_to_stop && pass == WaitingRunPass::default() {
        return pass;
    }
    update_hook_status(paths, |status| {
        let now = now_to_the_second();
        if pass.delivered > 0 {
            status.last_delivered_at = Some(now);
        }
        if let Some(reason) = &pass.last_failure {
            status.last_undelivered_at = Some(now);
            status.last_error = Some(reason.clone());
        }
        note_dropped(status, pass.given_up, &given_up_reason);
    });
    pass
}

pub use crate::claude_settings::{
    apply_claude_connect, plan_claude_connect, undo_claude_connect, ApplyFailure,
    ClaudeConnectPlan, ClaudeHooksReport, ConnectRefusal, ConnectResult, CLAUDE_HOOK_EVENTS,
};
use crate::claude_settings::{
    parse_failuremode_hook, replace_file, report_hooks, resolve_settings_target,
    backups_removed_words, prune_backups, text_without_failuremode_hooks, unused_backup_path,
    write_backup,
};

/// Adds the FailureMode `PostToolUse`, `PostToolUseFailure` and `Stop` hooks to a Claude
/// Code `settings.json`, after writing a timestamped backup beside it. Nothing else in the
/// file changes: see [`plan_claude_connect`] and [`apply_claude_connect`].
pub fn connect_claude_settings(
    settings_path: &Path,
    binary_path: &str,
    server_url: &str,
) -> Result<ConnectResult> {
    let plan = plan_claude_connect(settings_path, binary_path, server_url)
        .with_context(|| format!("'{}' was not changed", settings_path.display()))?;
    apply_claude_connect(&plan)
        .with_context(|| format!("'{}' was not changed", settings_path.display()))
}

/// Safely wraps an MCP server entry inside an MCP JSON config (`mcpServers.<name>`) with
/// `failuremode wrap --agent-id <name> --server <url> -- <original command...>` (with `.bak` backup).
pub fn connect_mcp_config(
    config_path: &Path,
    server_name: &str,
    binary_path: &str,
    server_url: &str,
) -> Result<ConnectResult> {
    let raw = fs::read_to_string(config_path)
        .with_context(|| format!("failed to read MCP config '{}'", config_path.display()))?;
    let mut root: Value = serde_json::from_str(&raw)
        .with_context(|| format!("invalid JSON in '{}'", config_path.display()))?;

    let backup_path = create_backup_if_exists(config_path)?;

    let servers = root
        .get_mut("mcpServers")
        .and_then(Value::as_object_mut)
        .context("MCP config missing `mcpServers` object")?;

    let entry = servers
        .get_mut(server_name)
        .and_then(Value::as_object_mut)
        .with_context(|| format!("MCP server '{server_name}' not found under `mcpServers`"))?;

    let orig_cmd = entry
        .get("command")
        .and_then(Value::as_str)
        .context("MCP server entry missing string `command`")?
        .to_string();

    if orig_cmd == binary_path || orig_cmd.ends_with("/failuremode") || orig_cmd == "failuremode" {
        return Ok(ConnectResult {
            config_path: config_path.to_path_buf(),
            backup_path,
            changed: false,
            summary: format!("MCP server '{server_name}' is already wrapped by FailureMode"),
            backups_removed: 0,
        });
    }

    let orig_args: Vec<String> = entry
        .get("args")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();

    let mut new_args = vec![
        "wrap".to_string(),
        "--agent-id".to_string(),
        server_name.to_string(),
        "--server".to_string(),
        server_url.to_string(),
        "--".to_string(),
        orig_cmd,
    ];
    new_args.extend(orig_args);

    entry.insert("command".to_string(), Value::String(binary_path.to_string()));
    entry.insert(
        "args".to_string(),
        Value::Array(new_args.into_iter().map(Value::String).collect()),
    );

    let pretty = serde_json::to_string_pretty(&root)?;
    fs::write(config_path, format!("{pretty}\n"))
        .with_context(|| format!("failed to write '{}'", config_path.display()))?;

    Ok(ConnectResult {
        config_path: config_path.to_path_buf(),
        backup_path,
        changed: true,
        summary: format!(
            "Wrapped MCP server '{server_name}' with FailureMode in {}",
            config_path.display()
        ),
        backups_removed: 0,
    })
}

fn create_backup_if_exists(path: &Path) -> Result<Option<PathBuf>> {
    if !path.exists() {
        return Ok(None);
    }
    let backup = unused_backup_path(path, "failuremode");
    fs::copy(path, &backup)
        .with_context(|| format!("failed to write backup '{}'", backup.display()))?;
    Ok(Some(backup))
}

/// Summary returned by `failuremode disconnect claude` / `failuremode disconnect mcp`.
#[derive(Debug, Clone)]
pub struct DisconnectResult {
    pub config_path: PathBuf,
    /// The copy of the file taken just before it was changed. `None` when nothing changed.
    pub backup_path: Option<PathBuf>,
    pub changed: bool,
    /// How many FailureMode entries were taken out.
    pub removed: usize,
    /// Set when the file is now a byte-for-byte copy of the backup `connect` made.
    pub restored_from: Option<PathBuf>,
    pub summary: String,
}

impl DisconnectResult {
    fn nothing(config_path: &Path, summary: String) -> Self {
        Self {
            config_path: config_path.to_path_buf(),
            backup_path: None,
            changed: false,
            removed: 0,
            restored_from: None,
            summary,
        }
    }
}

fn is_failuremode_hook(hook: &Value, binary_path: &str) -> bool {
    hook.get("command")
        .and_then(Value::as_str)
        .is_some_and(|command| parse_failuremode_hook(command, binary_path).is_some())
}

/// Takes the FailureMode hook commands out of a parsed Claude settings file, along with any
/// list or object left empty by doing so. Returns how many commands were removed.
fn strip_failuremode_hooks(root: &mut Value, binary_path: &str) -> usize {
    let Some(hooks) = root.get_mut("hooks").and_then(Value::as_object_mut) else {
        return 0;
    };

    let mut removed = 0;
    let mut emptied_events = Vec::new();
    for (event, entries) in hooks.iter_mut() {
        let Some(entries) = entries.as_array_mut() else {
            continue;
        };
        let mut removed_here = 0;
        entries.retain_mut(|entry| {
            let Some(inner) = entry.get_mut("hooks").and_then(Value::as_array_mut) else {
                return true;
            };
            let before = inner.len();
            inner.retain(|hook| !is_failuremode_hook(hook, binary_path));
            let taken = before - inner.len();
            removed_here += taken;
            !(taken > 0 && inner.is_empty())
        });
        if removed_here > 0 && entries.is_empty() {
            emptied_events.push(event.clone());
        }
        removed += removed_here;
    }

    for event in emptied_events {
        hooks.remove(&event);
    }
    if removed > 0 && hooks.is_empty() {
        if let Some(obj) = root.as_object_mut() {
            obj.remove("hooks");
        }
    }
    removed
}

/// An empty `hooks` object or an empty event list means the same as none at all. Dropping
/// them lets a settings file be compared with the backup `connect` made of it.
fn without_empty_hook_lists(mut root: Value) -> Value {
    if let Some(hooks) = root.get_mut("hooks").and_then(Value::as_object_mut) {
        hooks.retain(|_, entries| !entries.as_array().is_some_and(Vec::is_empty));
        if hooks.is_empty() {
            if let Some(obj) = root.as_object_mut() {
                obj.remove("hooks");
            }
        }
    }
    root
}

fn parse_json_or_empty_object(raw: &str) -> Option<Value> {
    let raw = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    if raw.trim().is_empty() {
        Some(json!({}))
    } else {
        serde_json::from_str(raw).ok()
    }
}

/// Counts the FailureMode hook commands in a Claude settings file, working or not. A
/// missing file has none.
pub fn count_failuremode_claude_hooks(settings_path: &Path, binary_path: &str) -> Result<usize> {
    Ok(inspect_claude_hooks(settings_path, binary_path, None)?.failuremode_hooks())
}

/// Reads the FailureMode hooks in a Claude settings file and says, event by event, whether
/// each would work: the program has to exist and be runnable, and when `expected_server` is
/// given the hook has to send its runs there. A missing file has no hooks.
pub fn inspect_claude_hooks(
    settings_path: &Path,
    binary_path: &str,
    expected_server: Option<&str>,
) -> Result<ClaudeHooksReport> {
    if !settings_path.exists() {
        return Ok(report_hooks(&json!({}), binary_path, expected_server));
    }
    let raw = fs::read_to_string(settings_path)
        .with_context(|| format!("failed to read '{}'", settings_path.display()))?;
    let root = parse_json_or_empty_object(&raw)
        .with_context(|| format!("invalid JSON in '{}'", settings_path.display()))?;
    Ok(report_hooks(&root, binary_path, expected_server))
}

/// The name the FailureMode plugin for Claude Code is listed under in a marketplace.
const PLUGIN_NAME: &str = "failuremode";

/// Looks for the FailureMode plugin for Claude Code turned on in a Claude settings file.
///
/// Claude Code records a plugin that is switched on as `"<name>@<where it came from>": true`
/// under `enabledPlugins`. Returns that key (`failuremode@failuremode`) when it is there and
/// set to `true`. A missing file has none.
///
/// Finding the key means the plugin's hooks are active for this person. Not finding it
/// proves less: a plugin can also be turned on inside one project, by an organization, or
/// for a single session, and none of those is written in this file.
pub fn enabled_failuremode_plugin(settings_path: &Path) -> Result<Option<String>> {
    if !settings_path.exists() {
        return Ok(None);
    }
    let raw = fs::read_to_string(settings_path)
        .with_context(|| format!("failed to read '{}'", settings_path.display()))?;
    let root = parse_json_or_empty_object(&raw)
        .with_context(|| format!("invalid JSON in '{}'", settings_path.display()))?;
    let Some(enabled) = root.get("enabledPlugins").and_then(Value::as_object) else {
        return Ok(None);
    };
    Ok(enabled
        .iter()
        .find(|(key, value)| {
            value.as_bool() == Some(true)
                && key
                    .split_once('@')
                    .is_some_and(|(name, origin)| name == PLUGIN_NAME && !origin.is_empty())
        })
        .map(|(key, _)| key.clone()))
}

/// Looks for a backup made by `connect` that holds exactly what the file should now contain.
/// `same` receives the parsed backup and decides. Newest backup first.
fn find_matching_connect_backup(
    path: &Path,
    same: impl Fn(Value) -> bool,
) -> Option<(PathBuf, Vec<u8>)> {
    let parent = path.parent()?;
    let prefix = format!("{}.failuremode.", path.file_name()?.to_string_lossy());
    let mut backups: Vec<PathBuf> = fs::read_dir(parent)
        .ok()?
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter(|candidate| {
            candidate
                .file_name()
                .map(|name| name.to_string_lossy())
                .is_some_and(|name| name.starts_with(&prefix) && name.ends_with(".bak"))
        })
        .collect();
    backups.sort();

    backups.into_iter().rev().find_map(|backup| {
        let bytes = fs::read(&backup).ok()?;
        let parsed = parse_json_or_empty_object(std::str::from_utf8(&bytes).ok()?)?;
        same(parsed).then_some((backup, bytes))
    })
}

/// The reverse of [`connect_claude_settings`]: takes every FailureMode hook out of a Claude
/// Code `settings.json`. The file is edited as text, so every other hook and setting keeps
/// its exact bytes. A timestamped backup is written before the file is changed, and the new
/// file takes the old one's place in one step. Nothing is written when there is nothing to
/// remove.
///
/// When a backup made by `connect` holds the same settings as the file without its hooks,
/// that backup's exact bytes are written back, so the file ends up as it was before
/// FailureMode touched it.
pub fn disconnect_claude_settings(
    settings_path: &Path,
    binary_path: &str,
) -> Result<DisconnectResult> {
    let not_changed = || format!("'{}' was not changed", settings_path.display());
    let target = resolve_settings_target(settings_path).with_context(not_changed)?;
    if !target.exists {
        return Ok(DisconnectResult::nothing(
            settings_path,
            format!(
                "Nothing to remove: {} does not exist.",
                settings_path.display()
            ),
        ));
    }
    let real = target.write_path.as_path();
    let nothing_of_ours = || {
        DisconnectResult::nothing(
            settings_path,
            format!(
                "Nothing to remove: there are no FailureMode hooks in {}.",
                settings_path.display()
            ),
        )
    };

    let bytes =
        fs::read(real).with_context(|| format!("failed to read '{}'", settings_path.display()))?;
    let whole = std::str::from_utf8(&bytes)
        .with_context(|| format!("'{}' is not UTF-8 text", settings_path.display()))?;
    let (bom, text) = match whole.strip_prefix('\u{feff}') {
        Some(rest) => ("\u{feff}", rest),
        None => ("", whole),
    };
    if text.trim().is_empty() {
        return Ok(nothing_of_ours());
    }
    let mut root: Value = serde_json::from_str(text)
        .with_context(|| format!("invalid JSON in '{}'", settings_path.display()))?;
    let removed = strip_failuremode_hooks(&mut root, binary_path);
    if removed == 0 {
        return Ok(nothing_of_ours());
    }

    let (edited_text, removed_in_text) =
        text_without_failuremode_hooks(text, binary_path).with_context(not_changed)?;
    let wanted = without_empty_hook_lists(root);
    let edited_ok = removed_in_text == removed
        && serde_json::from_str::<Value>(&edited_text)
            .is_ok_and(|edited| without_empty_hook_lists(edited) == wanted);
    if !edited_ok {
        anyhow::bail!(
            "'{}' was not changed: the FailureMode hooks could not be taken out in a way that is sure to leave everything else as it is",
            settings_path.display()
        );
    }

    let matching_backup = find_matching_connect_backup(settings_path, |mut backup| {
        strip_failuremode_hooks(&mut backup, binary_path) == 0
            && without_empty_hook_lists(backup) == wanted
    });

    let backup_path = write_backup(settings_path, real, &bytes, "failuremode-disconnect")
        .with_context(|| format!("failed to write a backup of '{}'", settings_path.display()))?;
    let (new_bytes, restored_from) = match matching_backup {
        Some((backup, backup_bytes)) => (backup_bytes, Some(backup)),
        None => (format!("{bom}{edited_text}").into_bytes(), None),
    };
    let unchanged = || matches!(fs::read(real), Ok(now) if now == bytes);
    if let Err(failure) = replace_file(real, &new_bytes, unchanged) {
        let _ = fs::remove_file(&backup_path);
        return Err(failure).with_context(not_changed);
    }

    let hooks_word = if removed == 1 { "hook" } else { "hooks" };
    let pruned = backups_removed_words(prune_backups(settings_path));
    Ok(DisconnectResult {
        config_path: settings_path.to_path_buf(),
        backup_path: Some(backup_path),
        changed: true,
        removed,
        summary: match &restored_from {
            Some(_) => format!(
                "Removed {removed} FailureMode {hooks_word} from {}. The file is back to exactly what it was before `failuremode connect claude`.{pruned}",
                settings_path.display()
            ),
            None => format!(
                "Removed {removed} FailureMode {hooks_word} from {}. Your other hooks and settings were kept.{pruned}",
                settings_path.display()
            ),
        },
        restored_from,
    })
}

fn create_disconnect_backup(path: &Path) -> Result<PathBuf> {
    let backup = unused_backup_path(path, "failuremode-disconnect");
    fs::copy(path, &backup)
        .with_context(|| format!("failed to write backup '{}'", backup.display()))?;
    Ok(backup)
}

/// Writes the edited file. When a backup from `connect` already holds the same settings, its
/// exact bytes are written back, so the file ends up as it was before FailureMode touched it.
fn write_disconnected(
    path: &Path,
    edited: &Value,
    matching_backup: Option<(PathBuf, Vec<u8>)>,
) -> Result<Option<PathBuf>> {
    match matching_backup {
        Some((backup, bytes)) => {
            fs::write(path, bytes)
                .with_context(|| format!("failed to write '{}'", path.display()))?;
            Ok(Some(backup))
        }
        None => {
            let pretty = serde_json::to_string_pretty(edited)?;
            fs::write(path, format!("{pretty}\n"))
                .with_context(|| format!("failed to write '{}'", path.display()))?;
            Ok(None)
        }
    }
}

fn is_failuremode_program(command: &str, binary_path: &str) -> bool {
    command == binary_path || command == "failuremode" || command.ends_with("/failuremode")
}

/// The command and arguments an `mcpServers` entry had before `failuremode connect mcp`
/// wrapped it. `None` when the entry is not one FailureMode wrapped.
fn original_mcp_command(
    entry: &Map<String, Value>,
    binary_path: &str,
) -> Option<(String, Vec<Value>)> {
    let command = entry.get("command").and_then(Value::as_str)?;
    if !is_failuremode_program(command, binary_path) {
        return None;
    }
    let args = entry.get("args").and_then(Value::as_array)?;
    if args.first().and_then(Value::as_str) != Some("wrap") {
        return None;
    }
    let separator = args.iter().position(|arg| arg.as_str() == Some("--"))?;
    let original_command = args.get(separator + 1).and_then(Value::as_str)?;
    Some((original_command.to_string(), args[separator + 2..].to_vec()))
}

/// Undoes `failuremode wrap` on one `mcpServers` entry. Returns `false` when the entry is
/// not one FailureMode wrapped.
fn unwrap_mcp_entry(entry: &mut Map<String, Value>, binary_path: &str) -> bool {
    let Some((original_command, original_args)) = original_mcp_command(entry, binary_path) else {
        return false;
    };
    entry.insert("command".to_string(), Value::String(original_command));
    if original_args.is_empty() {
        entry.remove("args");
    } else {
        entry.insert("args".to_string(), Value::Array(original_args));
    }
    true
}

/// A server with no `args` and one with an empty `args` list start the same program.
fn without_empty_mcp_args(mut root: Value) -> Value {
    if let Some(servers) = root.get_mut("mcpServers").and_then(Value::as_object_mut) {
        for entry in servers.values_mut().filter_map(Value::as_object_mut) {
            if entry.get("args").and_then(Value::as_array).is_some_and(Vec::is_empty) {
                entry.remove("args");
            }
        }
    }
    root
}

fn count_wrapped_mcp_servers(root: &Value, binary_path: &str) -> usize {
    root.get("mcpServers")
        .and_then(Value::as_object)
        .map(|servers| {
            servers
                .values()
                .filter_map(Value::as_object)
                .filter(|entry| original_mcp_command(entry, binary_path).is_some())
                .count()
        })
        .unwrap_or(0)
}

/// The reverse of [`connect_mcp_config`]: puts back the original `command` and `args` of the
/// named server, or of every server FailureMode wrapped when no name is given. A timestamped
/// backup is written before the file is changed. Nothing is written when there is nothing
/// to remove.
pub fn disconnect_mcp_config(
    config_path: &Path,
    server_name: Option<&str>,
    binary_path: &str,
) -> Result<DisconnectResult> {
    let raw = fs::read_to_string(config_path)
        .with_context(|| format!("failed to read MCP config '{}'", config_path.display()))?;
    let mut root: Value = serde_json::from_str(&raw)
        .with_context(|| format!("invalid JSON in '{}'", config_path.display()))?;

    let servers = root
        .get_mut("mcpServers")
        .and_then(Value::as_object_mut)
        .context("MCP config missing `mcpServers` object")?;

    let mut unwrapped: Vec<String> = Vec::new();
    match server_name {
        Some(name) => {
            let entry = servers
                .get_mut(name)
                .and_then(Value::as_object_mut)
                .with_context(|| format!("MCP server '{name}' not found under `mcpServers`"))?;
            if unwrap_mcp_entry(entry, binary_path) {
                unwrapped.push(name.to_string());
            }
        }
        None => {
            for (name, entry) in servers.iter_mut() {
                if let Some(entry) = entry.as_object_mut() {
                    if unwrap_mcp_entry(entry, binary_path) {
                        unwrapped.push(name.clone());
                    }
                }
            }
        }
    }

    if unwrapped.is_empty() {
        let summary = match server_name {
            Some(name) => format!(
                "Nothing to remove: MCP server '{name}' in {} is not wrapped by FailureMode.",
                config_path.display()
            ),
            None => format!(
                "Nothing to remove: no MCP server in {} is wrapped by FailureMode.",
                config_path.display()
            ),
        };
        return Ok(DisconnectResult::nothing(config_path, summary));
    }

    let wanted = without_empty_mcp_args(root.clone());
    let nothing_left_wrapped = count_wrapped_mcp_servers(&root, binary_path) == 0;
    let matching_backup = if nothing_left_wrapped {
        find_matching_connect_backup(config_path, |backup| {
            count_wrapped_mcp_servers(&backup, binary_path) == 0
                && without_empty_mcp_args(backup) == wanted
        })
    } else {
        None
    };

    let backup_path = create_disconnect_backup(config_path)?;
    let restored_from = write_disconnected(config_path, &root, matching_backup)?;

    let names = unwrapped
        .iter()
        .map(|name| format!("'{name}'"))
        .collect::<Vec<_>>()
        .join(", ");
    let servers_word = if unwrapped.len() == 1 { "server" } else { "servers" };
    Ok(DisconnectResult {
        config_path: config_path.to_path_buf(),
        backup_path: Some(backup_path),
        changed: true,
        removed: unwrapped.len(),
        summary: match &restored_from {
            Some(_) => format!(
                "Unwrapped MCP {servers_word} {names} in {}. The file is back to exactly what it was before `failuremode connect mcp`.",
                config_path.display()
            ),
            None => format!(
                "Unwrapped MCP {servers_word} {names} in {}. It starts the way it did before, and the rest of the file was kept.",
                config_path.display()
            ),
        },
        restored_from,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("fm-hook-unit-{label}-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn waiting_runs_past_the_limit_are_dropped_oldest_first_and_counted() {
        let dir = scratch_dir("limits");
        for index in 0..MAX_KEPT_RUNS + 3 {
            fs::write(dir.join(format!("20260101T000000Z-{index:04}.json")), "{}").unwrap();
        }
        fs::write(dir.join("20260101T000000Z-0000.json.lock"), "").unwrap();

        let (dropped, reason) = drop_beyond_limits(&dir);
        assert_eq!(dropped, 3);
        assert!(reason.contains("more than 200 runs"));
        let left = list_waiting(&dir);
        assert_eq!(left.len(), MAX_KEPT_RUNS);
        assert!(left[0].ends_with("20260101T000000Z-0003.json"), "the oldest went first");

        assert_eq!(drop_beyond_limits(&dir), (0, ""));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_waiting_run_is_claimed_by_one_hook_at_a_time() {
        let dir = scratch_dir("claim");
        let run_file = dir.join("20260101T000000Z-a.json");
        fs::write(&run_file, "{}").unwrap();

        assert!(claim_waiting_run(&run_file));
        assert!(!claim_waiting_run(&run_file), "a second hook must leave it alone");
        fs::remove_file(claim_path(&run_file)).unwrap();
        assert!(claim_waiting_run(&run_file));
        assert_eq!(list_waiting(&dir), vec![run_file], "a claim is not a waiting run");
        let _ = fs::remove_dir_all(&dir);
    }

    fn waiting_run(paths: &HookPaths, name: &str) -> PathBuf {
        fs::create_dir_all(&paths.undelivered_dir).unwrap();
        let file = paths.undelivered_dir.join(format!("20260101T000000Z-{name}.json"));
        fs::write(&file, json!({ "id": name }).to_string()).unwrap();
        file
    }

    const EVERY_WAITING_RUN: WaitingRunLimits = WaitingRunLimits {
        most_runs: usize::MAX,
        longest: None,
        stop_at_first_failure: false,
    };

    #[tokio::test]
    async fn a_pass_hands_over_each_waiting_run_once_and_leaves_a_claimed_one_alone() {
        let dir = scratch_dir("pass");
        let paths = HookPaths::under(&dir);
        waiting_run(&paths, "a");
        let being_sent = waiting_run(&paths, "b");
        waiting_run(&paths, "c");
        // Another process is sending "b" at this moment.
        fs::write(claim_path(&being_sent), "").unwrap();

        let mut handed_over = Vec::new();
        let pass = deliver_waiting_runs(&paths, EVERY_WAITING_RUN, || true, |payload| {
            handed_over.push(payload["id"].as_str().unwrap_or_default().to_string());
            async { Ok(()) }
        })
        .await;

        assert_eq!(handed_over, ["a", "c"]);
        assert_eq!((pass.delivered, pass.given_up, pass.failed), (2, 0, 0));
        assert_eq!(list_waiting(&paths.undelivered_dir), vec![being_sent.clone()]);
        assert!(claim_path(&being_sent).exists(), "the other process still holds its claim");
        let status = read_hook_status(&paths.status_file).unwrap().unwrap();
        assert_eq!(status.undelivered_count, 1);
        assert!(status.last_delivered_at.is_some());

        // A second pass finds nothing it may take, and hands nothing over twice.
        let again = deliver_waiting_runs(&paths, EVERY_WAITING_RUN, || true, |payload| {
            handed_over.push(payload["id"].as_str().unwrap_or_default().to_string());
            async { Ok(()) }
        })
        .await;
        assert_eq!(again.delivered, 0);
        assert_eq!(handed_over, ["a", "c"]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_pass_told_not_to_go_on_touches_nothing() {
        let dir = scratch_dir("pass-stopped");
        let paths = HookPaths::under(&dir);
        let run_file = waiting_run(&paths, "a");

        let pass = deliver_waiting_runs(&paths, EVERY_WAITING_RUN, || false, |_| async {
            panic!("nothing may be handed over")
        })
        .await;

        assert_eq!(pass, WaitingRunPass::default());
        assert_eq!(list_waiting(&paths.undelivered_dir), vec![run_file.clone()]);
        assert!(!claim_path(&run_file).exists());
        assert!(!paths.status_file.exists(), "the delivery record was not written");
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_run_that_fails_stays_and_a_refused_one_is_counted_as_given_up_on() {
        let dir = scratch_dir("pass-failed");
        let paths = HookPaths::under(&dir);
        let fails = waiting_run(&paths, "a");
        waiting_run(&paths, "b");

        let pass = deliver_waiting_runs(&paths, EVERY_WAITING_RUN, || true, |payload| async move {
            Err(EmitFailure {
                reason: "not this time".to_string(),
                rejected_for_good: payload["id"] == "b",
                too_large: false,
            })
        })
        .await;

        assert_eq!((pass.delivered, pass.given_up, pass.failed), (0, 1, 1));
        assert_eq!(list_waiting(&paths.undelivered_dir), vec![fails.clone()]);
        assert!(!claim_path(&fails).exists(), "the claim is let go so a later pass can try");
        let status = read_hook_status(&paths.status_file).unwrap().unwrap();
        assert_eq!(status.undelivered_count, 1);
        assert_eq!(status.dropped_count, 1);
        assert_eq!(status.last_error.as_deref(), Some("not this time"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_run_too_large_to_keep_is_counted_as_given_up_on() {
        let dir = scratch_dir("large");
        let paths = HookPaths::under(&dir);
        let huge = json!({ "id": "run-1", "blob": "x".repeat(MAX_KEPT_RUN_BYTES as usize + 1) });
        let failure = EmitFailure {
            reason: "connection refused".to_string(),
            rejected_for_good: false,
            too_large: false,
        };

        keep_undelivered(&paths, &huge, &failure);
        let status = read_hook_status(&paths.status_file).unwrap().unwrap();
        assert_eq!(status.undelivered_count, 0);
        assert_eq!(status.dropped_count, 1);
        assert!(status.last_dropped_reason.unwrap().contains("larger than 8 MB"));

        keep_undelivered(&paths, &json!({ "id": "run-2" }), &failure);
        let status = read_hook_status(&paths.status_file).unwrap().unwrap();
        assert_eq!(status.undelivered_count, 1);
        assert_eq!(status.dropped_count, 1);
        assert_eq!(status.last_error.as_deref(), Some("connection refused"));
        let _ = fs::remove_dir_all(&dir);
    }
}
