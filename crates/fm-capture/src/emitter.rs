use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use fm_core::{
    DeploymentMode, RedactedRun, RedactionSummary, RunIdentity, ShortenedRun, Span, UnredactedRun,
    RUN_SIZE_BUDGET_BYTES, RUN_SIZE_HARD_BUDGET_BYTES,
};
use fm_redact::{shorten_parts_to_fit, shorten_run_to_fit, Redactor};
use serde_json::{Map, Value};

use crate::claude_hook::{self, HookPaths};

/// Shared configuration for all zero-code capture adapters (`wrap`, `hook`, `proxy`).
#[derive(Debug, Clone)]
pub struct CaptureConfig {
    /// Target FailureMode server URL (e.g. `http://127.0.0.1:4318`).
    pub server_url: String,
    /// Optional Bearer API key for Hub or auth-enabled local servers.
    pub api_key: Option<String>,
    /// Agent identifier attributed to captured runs.
    pub agent_id: String,
    /// Department identifier attributed to captured runs.
    pub department_id: String,
    /// User identifier attributed to captured runs.
    pub user_id: String,
    /// Host identifier attributed to captured runs.
    pub host_id: String,
    /// Deployment mode (`Local` by default for workstation capture).
    pub deployment_mode: DeploymentMode,
    /// Strict timeout for fail-open emission so capture never stalls the caller.
    pub timeout_ms: u64,
    /// The FailureMode data folder (`~/.failuremode`). When set, `wrap`, `wrap-http` and
    /// `proxy` honour the pause switch kept there, keep a run the server did not take in its
    /// `undelivered` folder, and count it in `hook-status.json`, exactly as the hook does.
    /// `None` sends and forgets, which is what a test with no data folder wants.
    pub data_dir: Option<PathBuf>,
}

impl CaptureConfig {
    pub fn local_default(agent_id: impl Into<String>) -> Self {
        Self {
            server_url: std::env::var("FAILUREMODE_URL")
                .unwrap_or_else(|_| "http://127.0.0.1:4318".to_string()),
            api_key: std::env::var("FAILUREMODE_API_KEY").ok(),
            agent_id: agent_id.into(),
            department_id: std::env::var("FAILUREMODE_DEPARTMENT")
                .unwrap_or_else(|_| "local".to_string()),
            user_id: default_user_id(),
            host_id: default_host_id(),
            deployment_mode: DeploymentMode::Local,
            timeout_ms: 1500,
            data_dir: None,
        }
    }

    /// Keeps undelivered runs, and reads the pause switch, in this data folder.
    pub fn with_data_dir(mut self, data_dir: impl Into<PathBuf>) -> Self {
        self.data_dir = Some(data_dir.into());
        self
    }

    pub fn build_identity(&self, model: Option<String>) -> RunIdentity {
        RunIdentity {
            department_id: self.department_id.clone(),
            user_id: self.user_id.clone(),
            host_id: self.host_id.clone(),
            agent_id: self.agent_id.clone(),
            deployment_mode: self.deployment_mode,
            agent_version: Some(env!("CARGO_PKG_VERSION").to_string()),
            model,
        }
    }
}

/// Wire payload produced strictly from a [`RedactedRun`] so raw secrets never leave the
/// capture process, while carrying `failuremode.edge_redaction` metadata for `fm-server`.
#[derive(Debug, Clone)]
pub struct EdgeScrubbedPayload {
    pub redacted: RedactedRun,
    pub wire_json: Value,
}

impl EdgeScrubbedPayload {
    /// Builds the payload from a scrubbed run, shortened first if it is over the size a run
    /// may have ([`RUN_SIZE_BUDGET_BYTES`]).
    fn new(mut redacted: RedactedRun) -> Self {
        shorten_run_to_fit(&mut redacted, RUN_SIZE_BUDGET_BYTES);
        let wire_json = wire_json_of(&redacted);
        Self {
            redacted,
            wire_json,
        }
    }

    /// Adds counts from a scrub that ran earlier, on parts of this run, to its edge record.
    pub fn add_edge_counts(&mut self, earlier: RedactionSummary) {
        self.redacted.redaction_summary.merge(earlier);
        self.wire_json = wire_json_of(&self.redacted);
    }

    /// Shortens the run to `budget` bytes. Returns `false`, having changed nothing, when
    /// there was nothing more to leave out.
    pub fn shorten_to(&mut self, budget: usize) -> bool {
        if shorten_run_to_fit(&mut self.redacted, budget).is_none() {
            return false;
        }
        self.wire_json = wire_json_of(&self.redacted);
        true
    }
}

fn wire_json_of(redacted: &RedactedRun) -> Value {
    let mut attrs = redacted.attributes.clone();
    if let Ok(summary_val) = serde_json::to_value(&redacted.redaction_summary) {
        attrs.insert("failuremode.edge_redaction".to_string(), summary_val);
    }
    serde_json::json!({
        "id": redacted.id,
        "identity": redacted.identity,
        "started_at": redacted.started_at,
        "ended_at": redacted.ended_at,
        "status": redacted.status,
        "spans": redacted.spans,
        "final_output": redacted.final_output,
        "output_item_count": redacted.output_item_count,
        "token_count": redacted.token_count,
        "mission_override": redacted.mission_override,
        "attributes": attrs,
    })
}

/// Shortens a run that is already in its wire form, such as one read back from the
/// `undelivered` folder. Returns what was left out, or `None` when nothing changed.
pub fn shorten_wire_json(wire_json: &mut Value, budget: usize) -> Option<ShortenedRun> {
    let run = wire_json.as_object_mut()?;
    let mut spans: Vec<Span> = serde_json::from_value(run.get("spans")?.clone()).ok()?;
    let mut final_output = run.get("final_output").cloned().unwrap_or(Value::Null);
    let mut attributes = run
        .get("attributes")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let left_out = shorten_parts_to_fit(&mut spans, &mut final_output, &mut attributes, budget)?;
    run.insert("spans".to_string(), serde_json::to_value(spans).ok()?);
    run.insert("final_output".to_string(), final_output);
    run.insert("attributes".to_string(), Value::Object(attributes));
    Some(left_out)
}

/// Why a scrubbed run could not be handed to the FailureMode server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmitFailure {
    /// A few plain words, safe to show a person: `connection refused`, `timed out`,
    /// `the server answered HTTP 503`. Never contains a URL, a key or any payload.
    pub reason: String,
    /// True when the server read the run and refused it, so a retry cannot succeed.
    pub rejected_for_good: bool,
    /// True when the answer was "too large" (HTTP 413). The same run, shortened, may be taken.
    pub too_large: bool,
}

impl EmitFailure {
    /// A failure that is not about the size of the run.
    pub fn new(reason: impl Into<String>, rejected_for_good: bool) -> Self {
        Self {
            reason: reason.into(),
            rejected_for_good,
            too_large: false,
        }
    }
}

fn describe_send_error(err: &reqwest::Error) -> String {
    if err.is_timeout() {
        return "timed out".to_string();
    }
    if err.is_connect() {
        let mut source = std::error::Error::source(err);
        while let Some(inner) = source {
            if let Some(io_err) = inner.downcast_ref::<std::io::Error>() {
                if io_err.kind() == std::io::ErrorKind::ConnectionRefused {
                    return "connection refused".to_string();
                }
            }
            source = inner.source();
        }
        return "could not connect".to_string();
    }
    "the request failed".to_string()
}

/// Edge-redacting, strictly fail-open HTTP emitter for captured runs.
#[derive(Clone)]
pub struct CaptureEmitter {
    config: CaptureConfig,
    redactor: Redactor,
    client: reqwest::Client,
    /// Background sends that have not finished yet. See [`CaptureEmitter::wait_for_pending`].
    pending: Arc<AtomicUsize>,
}

/// Takes one off the count of unfinished background sends, however the send ends.
struct PendingSend(Arc<AtomicUsize>);

impl Drop for PendingSend {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl CaptureEmitter {
    pub fn new(config: CaptureConfig) -> Self {
        let timeout = Duration::from_millis(config.timeout_ms.max(100));
        let client = reqwest::Client::builder()
            .timeout(timeout)
            .connect_timeout(Duration::from_millis(config.timeout_ms.clamp(100, 1000)))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());

        Self {
            config,
            redactor: Redactor::with_stage("edge"),
            client,
            pending: Arc::new(AtomicUsize::new(0)),
        }
    }

    pub fn config(&self) -> &CaptureConfig {
        &self.config
    }

    /// Scrubs an `UnredactedRun` at the capture edge before any serialization or network I/O.
    /// Images and other binary data are replaced by a note, and a run that is still over the
    /// size a run may have is shortened.
    pub fn prepare_scrubbed(&self, run: UnredactedRun) -> EdgeScrubbedPayload {
        EdgeScrubbedPayload::new(self.redactor.scrub(run))
    }

    /// Scrubs at the edge and POSTs to `{server_url}/v1/runs`.
    /// Never panics; returns `false` on any network/HTTP error so callers stay fail-open.
    ///
    /// With a data folder set, failing open is not failing in silence:
    /// - while capture is paused the run is not sent, and it is added to the tally of runs
    ///   not recorded;
    /// - a run the server did not take is kept in the `undelivered` folder and counted in
    ///   `hook-status.json`, and the next run that gets through sends it again.
    ///
    /// Callers run this on a background task, so none of it holds up the agent or the proxy.
    pub async fn emit_fail_open(&self, run: UnredactedRun) -> bool {
        let Some(data_dir) = self.config.data_dir.as_deref() else {
            let mut prepared = self.prepare_scrubbed(run);
            return self.send_prepared(&mut prepared).await.is_ok();
        };

        let pause_file = crate::pause::pause_file_in(data_dir);
        if crate::pause::is_paused(&pause_file) {
            crate::pause::note_not_recorded(&pause_file, 1);
            return false;
        }

        let paths = HookPaths::under(data_dir);
        let mut prepared = self.prepare_scrubbed(run);
        match self.send_prepared(&mut prepared).await {
            Ok(()) => {
                claude_hook::update_hook_status(&paths, |status| {
                    status.last_delivered_at = Some(claude_hook::now_to_the_second());
                });
                claude_hook::retry_undelivered(self, &paths).await;
                true
            }
            Err(failure) => {
                claude_hook::keep_undelivered(&paths, &prepared.wire_json, &failure);
                false
            }
        }
    }

    /// Sends a prepared run. When the answer is "too large", the run is shortened to
    /// [`RUN_SIZE_HARD_BUDGET_BYTES`] and sent once more before the failure is returned.
    /// `prepared` is left as it was last sent, so a caller that keeps it keeps that form.
    pub async fn send_prepared(&self, prepared: &mut EdgeScrubbedPayload) -> Result<(), EmitFailure> {
        match self.send_scrubbed(&prepared.wire_json).await {
            Err(failure) if failure.too_large => {
                if prepared.shorten_to(RUN_SIZE_HARD_BUDGET_BYTES) {
                    self.send_scrubbed(&prepared.wire_json).await
                } else {
                    Err(failure)
                }
            }
            other => other,
        }
    }

    /// [`CaptureEmitter::send_prepared`] for a run already in its wire form, such as one read
    /// back from the `undelivered` folder.
    pub async fn send_wire_json(&self, mut wire_json: Value) -> Result<(), EmitFailure> {
        match self.send_scrubbed(&wire_json).await {
            Err(failure) if failure.too_large => {
                if shorten_wire_json(&mut wire_json, RUN_SIZE_HARD_BUDGET_BYTES).is_some() {
                    self.send_scrubbed(&wire_json).await
                } else {
                    Err(failure)
                }
            }
            other => other,
        }
    }

    /// POSTs an already scrubbed wire payload to `{server_url}/v1/runs`.
    /// Never panics. On failure it says why in a few plain words, so the caller can keep
    /// the payload for a later attempt and count it instead of losing it without a trace.
    pub async fn send_scrubbed(&self, wire_json: &Value) -> Result<(), EmitFailure> {
        // `async=true` accepts the run before the critic runs. A live critic can take
        // longer than this client's timeout, and a cancelled request would drop the run.
        let url = format!(
            "{}/v1/runs?async=true",
            self.config.server_url.trim_end_matches('/')
        );

        let mut req = self.client.post(&url).json(wire_json);
        if let Some(key) = self
            .config
            .api_key
            .as_deref()
            .map(str::trim)
            .filter(|k| !k.is_empty())
        {
            req = req.bearer_auth(key);
        }

        match req.send().await {
            Ok(resp) if resp.status().is_success() => Ok(()),
            Ok(resp) => {
                let status = resp.status();
                tracing::debug!(
                    status = %status,
                    url = %url,
                    "FailureMode capture emit received non-2xx (fail-open)"
                );
                Err(EmitFailure {
                    reason: format!("the server answered HTTP {}", status.as_u16()),
                    // The server read the run and refused it. Sending the same bytes again
                    // will get the same answer.
                    rejected_for_good: matches!(status.as_u16(), 400 | 413 | 422),
                    too_large: status.as_u16() == 413,
                })
            }
            Err(err) => {
                tracing::debug!(
                    error = %err,
                    url = %url,
                    "FailureMode capture emit unreachable (fail-open)"
                );
                Err(EmitFailure::new(describe_send_error(&err), false))
            }
        }
    }

    /// Fire-and-forget non-blocking emit on a background Tokio task.
    pub fn spawn_emit(&self, run: UnredactedRun) {
        let emitter = self.clone();
        self.pending.fetch_add(1, Ordering::SeqCst);
        let pending = PendingSend(Arc::clone(&self.pending));
        tokio::spawn(async move {
            let _pending = pending;
            let _ = emitter.emit_fail_open(run).await;
        });
    }

    /// Waits for background sends started with [`CaptureEmitter::spawn_emit`] to finish, for
    /// at most `longest`. Returns at once when none is running. `failuremode wrap` calls this
    /// after the wrapped program has already exited, so a run that is still being sent, or
    /// being saved because the server did not answer, is not cut off by the wrapper leaving.
    pub async fn wait_for_pending(&self, longest: Duration) {
        let started = Instant::now();
        while self.pending.load(Ordering::SeqCst) > 0 && started.elapsed() < longest {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

/// Scrubs `text`, then cuts it to `max_chars` characters.
///
/// The order matters. A short excerpt cut first can end in the middle of a key or a token, and
/// half a secret no longer looks like one, so it would be stored as ordinary text.
pub fn scrub_then_truncate(text: &str, max_chars: usize) -> String {
    static EXCERPT_REDACTOR: std::sync::OnceLock<Redactor> = std::sync::OnceLock::new();
    let redactor = EXCERPT_REDACTOR.get_or_init(|| Redactor::with_stage("edge"));
    let (scrubbed, _) = redactor.scrub_str(text);
    scrubbed.chars().take(max_chars).collect()
}

pub fn default_user_id() -> String {
    std::env::var("FAILUREMODE_USER")
        .or_else(|_| std::env::var("USER"))
        .or_else(|_| std::env::var("USERNAME"))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "local-user".to_string())
}

pub fn default_host_id() -> String {
    std::env::var("FAILUREMODE_HOST_ID")
        .or_else(|_| std::env::var("HOSTNAME"))
        .or_else(|_| std::env::var("COMPUTERNAME"))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "local-host".to_string())
}

/// Heuristically extracts an embedded HTTP status code, pagination indicator, or item count
/// from a structured tool output value so Tier-1 checks fire reliably on wrapped MCP/hook/proxy spans.
pub fn inspect_tool_payload(
    val: &Value,
    span_attrs: &mut Map<String, Value>,
) -> (Option<u16>, Option<u64>) {
    let parsed_owned;
    let target = if let Value::String(s) = val {
        let t = s.trim();
        if (t.starts_with('{') && t.ends_with('}')) || (t.starts_with('[') && t.ends_with(']')) {
            if let Ok(v) = serde_json::from_str::<Value>(t) {
                parsed_owned = v;
                &parsed_owned
            } else {
                val
            }
        } else {
            val
        }
    } else {
        val
    };

    let mut http_status: Option<u16> = None;
    let mut item_count: Option<u64> = None;

    match target {
        Value::Array(arr) => {
            item_count = Some(arr.len() as u64);
        }
        Value::Object(obj) => {
            for key in ["http_status", "status_code", "statusCode", "status"] {
                if let Some(code) = obj.get(key).and_then(Value::as_u64) {
                    if (100..=599).contains(&code) {
                        http_status = Some(code as u16);
                        span_attrs
                            .insert("http.response.status_code".to_string(), Value::from(code));
                        break;
                    }
                }
            }

            if let Some(Value::Bool(true)) = obj.get("has_more") {
                span_attrs.insert("pagination.has_more".to_string(), Value::Bool(true));
            }
            if let Some(Value::Bool(true)) = obj.get("truncated") {
                span_attrs.insert("pagination.truncated".to_string(), Value::Bool(true));
            }
            for cursor_key in ["next_cursor", "next_page_token", "nextPageToken", "cursor"] {
                if let Some(Value::String(c)) = obj.get(cursor_key) {
                    if !c.trim().is_empty() {
                        span_attrs.insert(
                            "pagination.next_cursor".to_string(),
                            Value::String(c.clone()),
                        );
                        break;
                    }
                }
            }

            for list_key in ["items", "results", "leads", "records", "rows", "data"] {
                if let Some(Value::Array(arr)) = obj.get(list_key) {
                    item_count = Some(arr.len() as u64);
                    break;
                }
            }
        }
        _ => {}
    }

    (http_status, item_count)
}
