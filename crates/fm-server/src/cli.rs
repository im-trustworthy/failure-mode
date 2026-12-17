use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{bail, Context, Result};
use chrono::Utc;
use clap::{Args, Parser, Subcommand};
use fm_core::{ApiKeyRecord, RoleScope};
use fm_critic::{
    AnthropicProvider, CriticWorker, DeterministicReplayProvider, GeminiProvider,
    OpenAiCompatibleProvider, DEFAULT_ANTHROPIC_BASE_URL, DEFAULT_ANTHROPIC_MODEL,
};
use fm_store::{hash_api_key, Store};
use serde_json::json;
use uuid::Uuid;

use crate::state::default_user_name;

/// FailureMode silent-failure detection server & local companion.
#[derive(Debug, Parser)]
#[command(
    name = "failuremode",
    version,
    about = "Catches silent failures in AI agents: answers that hide a failed or cut-off tool call"
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Commands,
}

#[derive(Debug, Subcommand)]
pub enum Commands {
    /// Run FailureMode on this computer: the companion that records your agents and serves the dashboard.
    Local(LocalArgs),
    /// Open the dashboard in your browser. `failuremode open inbox` opens the Inbox, and `--hub` opens your team's hub.
    Open(OpenArgs),
    /// Run the team hub: one shared place that companions send their runs to, opened with API keys.
    Server(ServerArgs),
    /// Record what an MCP server returns by starting it through FailureMode. The server keeps working if FailureMode is down.
    Wrap(WrapArgs),
    /// The same as `wrap`, for an MCP server that is reached over HTTP.
    WrapHttp(WrapHttpArgs),
    /// Take one Claude Code hook event on stdin. Claude Code runs this by itself after `failuremode connect claude`.
    Hook(HookArgs),
    /// Let FailureMode watch Claude Code or an MCP server. A backup of the file it changes is written first.
    Connect(ConnectArgs),
    /// Record model calls: point an agent's `ANTHROPIC_BASE_URL`, `OPENAI_BASE_URL` or `XAI_BASE_URL` at this and it passes them on.
    Proxy(ProxyArgs),
    /// Keep FailureMode running in the background, starting at login (`launchd` on macOS, `systemd --user` on Linux).
    Install(InstallArgs),
    /// Remove the background service and nothing else. To take everything out, use `failuremode remove`.
    Uninstall(UninstallArgs),
    /// Show what FailureMode is doing on this computer, on one screen.
    Status(StatusArgs),
    /// Stop recording for a while. Nothing is deleted and everything else keeps running.
    Pause(PauseArgs),
    /// Start recording again after `failuremode pause`.
    Resume(ResumeArgs),
    /// Stop the background service without removing it.
    Stop(ServiceControlArgs),
    /// Start the background service again after `failuremode stop`.
    Start(ServiceControlArgs),
    /// Undo `failuremode connect`: take FailureMode back out of Claude Code or an MCP config.
    Disconnect(DisconnectArgs),
    /// Take FailureMode off this computer: the service, the hooks, the settings and, if you ask, your data.
    Remove(RemoveArgs),
    /// Check every part of FailureMode on this computer and say what needs attention.
    Doctor(DoctorArgs),
    /// Run saved failures again, to prove a fix or to guard against a repeat in CI (`failuremode replay <fixture.json...>`).
    Replay(ReplayArgs),
    /// Run the FailureMode tool server (MCP over stdio), so a coding agent can help you set FailureMode up, read the Inbox and check a fix.
    Mcp(McpArgs),
    /// Check whether a newer FailureMode has been released. It only checks; it changes nothing.
    Update(UpdateArgs),
    /// Take images and other binary data out of runs stored by an earlier version. It only looks, until you add `--apply`.
    StripBinary(StripBinaryArgs),
}

#[derive(Debug, Clone, Args)]
pub struct StripBinaryArgs {
    /// SQLite database path (defaults to `~/.failuremode/state.db`).
    #[arg(long, default_value_t = default_local_db_path(), env = "FAILUREMODE_DB")]
    pub db: String,

    /// Replace what was found with a note. Without this, nothing is changed. It cannot be undone.
    #[arg(long)]
    pub apply: bool,

    /// Print the result as JSON.
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Clone, Args)]
pub struct OpenArgs {
    /// What to open: `inbox`, a run ID, or an issue ID such as `FM-83BD57B5`. Without it,
    /// the dashboard opens on its first page.
    #[arg(value_name = "WHAT")]
    pub what: Option<String>,

    /// Open the team hub this computer sends its runs to. Without it, `open` always means
    /// this computer's own dashboard.
    #[arg(long, default_value_t = false, conflicts_with = "server")]
    pub hub: bool,

    /// Print the address and open nothing. For remote shells and scripts.
    #[arg(long, default_value_t = false)]
    pub print: bool,

    /// Where the companion listens. Without it, FailureMode uses `FAILUREMODE_URL`, then
    /// looks where the background service was installed, then at `http://127.0.0.1:4318`.
    // `FAILUREMODE_URL` is read in `run_open`, not here: an environment value would count as
    // given and make `--hub` refuse to run for everyone who sets it for the hooks.
    #[arg(long)]
    pub server: Option<String>,

    /// Run this program with the address instead of the system's browser opener. For tests.
    #[arg(long, hide = true, env = "FAILUREMODE_OPEN_WITH")]
    pub open_with: Option<String>,
}

#[derive(Debug, Clone, Args)]
pub struct UpdateArgs {
    /// Only check for updates without modifying any files.
    #[arg(long, default_value_t = true)]
    pub check: bool,

    /// Ask this address for the latest release instead of GitHub. For tests.
    #[arg(long, hide = true, env = "FAILUREMODE_RELEASES_URL")]
    pub releases_url: Option<String>,
}

#[derive(Debug, Clone, Args)]
pub struct McpArgs {
    /// SQLite database path containing redacted runs and tracked issues.
    #[arg(long, default_value_t = default_local_db_path(), env = "FAILUREMODE_DB")]
    pub db: String,

    /// The FailureMode companion the setup tools talk to, and the address a connected agent
    /// sends its runs to.
    #[arg(long, default_value = "http://127.0.0.1:4318", env = "FAILUREMODE_URL")]
    pub server: String,

    /// API key for a FailureMode that asks for one. Saving a contract needs an engineer key.
    #[arg(long, env = "FAILUREMODE_API_KEY")]
    pub api_key: Option<String>,

    /// Set by the FailureMode plugin for Claude Code when it starts the tool server. The
    /// plugin brings its own hooks, so the setup tools then never add a second copy.
    #[arg(
        long,
        hide = true,
        env = "FAILUREMODE_PLUGIN",
        action = clap::ArgAction::SetTrue,
        value_parser = clap::builder::FalseyValueParser::new()
    )]
    pub from_plugin: bool,

    /// Run this program with the address instead of the system's browser opener. For tests.
    #[arg(long, hide = true, env = "FAILUREMODE_OPEN_WITH")]
    pub open_with: Option<String>,
}

#[derive(Debug, Clone, Args)]
pub struct ReplayArgs {
    /// One or more redacted ReplayFixture JSON files to evaluate.
    #[arg(required = true)]
    pub fixtures: Vec<PathBuf>,

    /// Fix-verification mode: assert every replayed fixture now evaluates cleanly as Healthy.
    #[arg(long, default_value_t = false)]
    pub expect_healthy: bool,

    /// Output replay results as machine-readable JSON.
    #[arg(long, default_value_t = false)]
    pub json: bool,
}

#[derive(Debug, Clone, Args)]
pub struct InstallArgs {
    /// Bind host address for the background daemon.
    #[arg(long, default_value = "127.0.0.1")]
    pub host: String,

    /// Bind port for the background daemon.
    #[arg(long, default_value_t = 4318)]
    pub port: u16,

    /// SQLite database path.
    #[arg(long, default_value_t = default_local_db_path())]
    pub db: String,

    /// Default department identifier.
    #[arg(long, default_value = "local", env = "FAILUREMODE_DEPARTMENT")]
    pub department: String,

    /// Optional central Hub URL for background redacted sync.
    #[arg(long, env = "FAILUREMODE_SYNC_TO")]
    pub sync_to: Option<String>,

    /// Maximum local run age in days before background pruning.
    #[arg(long, default_value_t = 14)]
    pub retention_days: u32,

    /// Maximum local SQLite DB size in MiB before oldest-run eviction.
    #[arg(long, default_value_t = 500)]
    pub max_db_mb: u64,

    /// Print the generated plist/unit without writing or loading it.
    #[arg(long, default_value_t = false)]
    pub dry_run: bool,

    /// Write the service file without calling `launchctl load` / `systemctl enable`.
    #[arg(long, default_value_t = false)]
    pub no_load: bool,
}

#[derive(Debug, Clone, Args)]
pub struct UninstallArgs {
    /// Remove the unit file without calling `launchctl unload` / `systemctl disable`.
    #[arg(long, default_value_t = false)]
    pub no_unload: bool,
}

#[derive(Debug, Clone, Args)]
pub struct StatusArgs {
    /// Where the companion listens.
    #[arg(long, default_value = "http://127.0.0.1:4318", env = "FAILUREMODE_URL")]
    pub server: String,

    /// Path to Claude settings.json (defaults to `~/.claude/settings.json`, or to
    /// `settings.json` in `CLAUDE_CONFIG_DIR` when that is set).
    #[arg(long)]
    pub settings_path: Option<PathBuf>,

    /// Print the status as JSON.
    #[arg(long, default_value_t = false)]
    pub json: bool,
}

#[derive(Debug, Clone, Args)]
pub struct PauseArgs {
    /// How long to pause, such as `30m`, `2h` or `1d`. Without it, capture stays paused
    /// until `failuremode resume`.
    #[arg(long = "for", value_name = "TIME", value_parser = crate::lifecycle::parse_pause_length)]
    pub length: Option<chrono::Duration>,

    /// A note to yourself about why, shown by `failuremode status`.
    #[arg(long)]
    pub reason: Option<String>,

    /// Print the result as JSON.
    #[arg(long, default_value_t = false)]
    pub json: bool,
}

#[derive(Debug, Clone, Args)]
pub struct ResumeArgs {
    /// Print the result as JSON.
    #[arg(long, default_value_t = false)]
    pub json: bool,
}

#[derive(Debug, Clone, Args)]
pub struct ServiceControlArgs {
    /// Where the companion listens. Used to check that it really stopped or started.
    #[arg(long, default_value = "http://127.0.0.1:4318", env = "FAILUREMODE_URL")]
    pub server: String,

    /// Print the result as JSON.
    #[arg(long, default_value_t = false)]
    pub json: bool,
}

#[derive(Debug, Clone, Args)]
pub struct DisconnectArgs {
    #[command(subcommand)]
    pub target: DisconnectTarget,
}

#[derive(Debug, Clone, Subcommand)]
pub enum DisconnectTarget {
    /// Take the FailureMode hooks out of Claude Code settings.json (a backup is written first).
    Claude {
        /// Path to Claude settings.json (defaults to `~/.claude/settings.json`, or to
        /// `settings.json` in `CLAUDE_CONFIG_DIR` when that is set).
        #[arg(long)]
        settings_path: Option<PathBuf>,
        /// Print the result as JSON.
        #[arg(long, default_value_t = false)]
        json: bool,
    },
    /// Put a wrapped MCP server back to its original command (a backup is written first).
    Mcp {
        /// Path to MCP JSON config file (e.g. Claude Desktop `claude_desktop_config.json`).
        #[arg(long)]
        config: PathBuf,
        /// Server key under `mcpServers` to unwrap. Without it, every server FailureMode
        /// wrapped in this file is unwrapped.
        #[arg(long)]
        server_name: Option<String>,
        /// Print the result as JSON.
        #[arg(long, default_value_t = false)]
        json: bool,
    },
}

#[derive(Debug, Clone, Args)]
pub struct RemoveArgs {
    /// Also delete your data in `~/.failuremode` (the database, session buffers and logs).
    /// Without this the data is kept.
    #[arg(long, default_value_t = false)]
    pub delete_data: bool,

    /// Show what would be removed, and change nothing.
    #[arg(long, default_value_t = false)]
    pub dry_run: bool,

    /// Do not ask before removing. Your data is still kept unless `--delete-data` is given.
    #[arg(long, short = 'y', default_value_t = false)]
    pub yes: bool,

    /// Where the companion listens. Data is not deleted while something still answers here.
    #[arg(long, default_value = "http://127.0.0.1:4318", env = "FAILUREMODE_URL")]
    pub server: String,

    /// Path to Claude settings.json (defaults to `~/.claude/settings.json`, or to
    /// `settings.json` in `CLAUDE_CONFIG_DIR` when that is set).
    #[arg(long)]
    pub settings_path: Option<PathBuf>,

    /// Print the checklist as JSON. Needs `--yes` or `--dry-run`.
    #[arg(long, default_value_t = false)]
    pub json: bool,
}

#[derive(Debug, Clone, Args)]
pub struct DoctorArgs {
    /// Target FailureMode daemon URL to probe.
    #[arg(long, default_value = "http://127.0.0.1:4318", env = "FAILUREMODE_URL")]
    pub server: String,

    /// SQLite database path to inspect.
    #[arg(long, default_value_t = default_local_db_path(), env = "FAILUREMODE_DB")]
    pub db: String,

    /// Optional path to `config.toml`.
    #[arg(long)]
    pub config: Option<PathBuf>,

    /// Path to Claude settings.json (defaults to `~/.claude/settings.json`, or to
    /// `settings.json` in `CLAUDE_CONFIG_DIR` when that is set). The same
    /// option as on `failuremode status` and `failuremode connect claude`, so all three
    /// can look at one file.
    #[arg(long)]
    pub settings_path: Option<PathBuf>,

    /// Expected max SQLite DB budget in MiB.
    #[arg(long, default_value_t = 500)]
    pub max_db_mb: u64,

    /// The hub the companion sends its runs to, when it was started with `--sync-to`. Doctor
    /// checks that the hub answers and that it takes the sync key.
    #[arg(long, env = "FAILUREMODE_SYNC_TO")]
    pub sync_to: Option<String>,

    /// The sync key the companion was started with (`--sync-api-key`). It is sent to the hub
    /// to check it, and never printed.
    #[arg(long, env = "FAILUREMODE_SYNC_API_KEY", hide_env_values = true)]
    pub sync_api_key: Option<String>,

    /// Output diagnostics as machine-readable JSON.
    #[arg(long, default_value_t = false)]
    pub json: bool,
}

#[derive(Debug, Clone, Args)]
pub struct WrapArgs {
    /// Target FailureMode server URL.
    #[arg(long, default_value = "http://127.0.0.1:4318", env = "FAILUREMODE_URL")]
    pub server: String,

    /// Optional Bearer API key for authenticated FailureMode endpoints.
    #[arg(long, env = "FAILUREMODE_API_KEY")]
    pub api_key: Option<String>,

    /// Agent identifier attributed to wrapped MCP tool calls (defaults to command basename).
    #[arg(long)]
    pub agent_id: Option<String>,

    /// Department identifier attributed to captured runs.
    #[arg(long, default_value = "local", env = "FAILUREMODE_DEPARTMENT")]
    pub department: String,

    /// Opt-in: append a non-destructive advisory notice to MCP tool responses when `has_more: true`.
    #[arg(long, default_value_t = false)]
    pub pagination_nudge: bool,

    /// Wrapped MCP server command and arguments (pass after `--`).
    #[arg(last = true, required = true)]
    pub command: Vec<String>,
}

#[derive(Debug, Clone, Args)]
pub struct WrapHttpArgs {
    /// Upstream remote Streamable HTTP / SSE MCP server base URL.
    #[arg(long)]
    pub upstream: String,

    /// Bind host address for the local MCP HTTP wrapper.
    #[arg(long, default_value = "127.0.0.1")]
    pub host: String,

    /// Bind port for the local MCP HTTP wrapper.
    #[arg(long, default_value_t = 4322)]
    pub port: u16,

    /// Target FailureMode server URL.
    #[arg(long, default_value = "http://127.0.0.1:4318", env = "FAILUREMODE_URL")]
    pub server: String,

    /// Optional Bearer API key for FailureMode server.
    #[arg(long, env = "FAILUREMODE_API_KEY")]
    pub api_key: Option<String>,

    /// Agent identifier attributed to wrapped remote MCP tool calls.
    #[arg(long, default_value = "remote-mcp")]
    pub agent_id: String,

    /// Department identifier attributed to captured runs.
    #[arg(long, default_value = "local", env = "FAILUREMODE_DEPARTMENT")]
    pub department: String,

    /// Opt-in: append a non-destructive advisory notice to JSON MCP responses when `has_more: true`.
    #[arg(long, default_value_t = false)]
    pub pagination_nudge: bool,
}

#[derive(Debug, Clone, Args)]
pub struct HookArgs {
    /// Hook event name override (`post-tool-use`, `post-tool-use-failure`, `stop`).
    #[arg(long)]
    pub event: Option<String>,

    /// Target FailureMode server URL.
    #[arg(long, default_value = "http://127.0.0.1:4318", env = "FAILUREMODE_URL")]
    pub server: String,

    /// Optional Bearer API key.
    #[arg(long, env = "FAILUREMODE_API_KEY")]
    pub api_key: Option<String>,

    /// Agent identifier attributed to Claude hook runs.
    #[arg(long, default_value = "claude-code")]
    pub agent_id: String,

    /// Department identifier attributed to Claude hook runs.
    #[arg(long, default_value = "local", env = "FAILUREMODE_DEPARTMENT")]
    pub department: String,
}

#[derive(Debug, Clone, Args)]
pub struct ConnectArgs {
    #[command(subcommand)]
    pub target: ConnectTarget,
}

#[derive(Debug, Clone, Subcommand)]
pub enum ConnectTarget {
    /// Add the FailureMode hooks to Claude Code settings.json (a backup is written first).
    Claude {
        /// Path to Claude settings.json (defaults to `~/.claude/settings.json`, or to
        /// `settings.json` in `CLAUDE_CONFIG_DIR` when that is set).
        #[arg(long)]
        settings_path: Option<PathBuf>,
        /// Target FailureMode server URL.
        #[arg(long, default_value = "http://127.0.0.1:4318", env = "FAILUREMODE_URL")]
        server: String,
    },
    /// Start one MCP server in a config file through `failuremode wrap` (a backup is written first).
    Mcp {
        /// Path to MCP JSON config file (e.g. Claude Desktop `claude_desktop_config.json`).
        #[arg(long)]
        config: PathBuf,
        /// Server key under `mcpServers` to wrap.
        #[arg(long)]
        server_name: String,
        /// Target FailureMode server URL.
        #[arg(long, default_value = "http://127.0.0.1:4318", env = "FAILUREMODE_URL")]
        server: String,
    },
}

#[derive(Debug, Clone, Args)]
pub struct ProxyArgs {
    /// Bind host address for the reverse proxy.
    #[arg(long, default_value = "127.0.0.1")]
    pub host: String,

    /// Bind port for the reverse proxy (point `XAI_BASE_URL` / `ANTHROPIC_BASE_URL` / `OPENAI_BASE_URL` here).
    #[arg(long, default_value_t = 4320)]
    pub port: u16,

    /// Upstream provider preset (`auto | xai | anthropic | openai`). `auto` forwards a request
    /// only when its path, headers or key prefix identify the vendor, and answers 502 otherwise.
    #[arg(long, default_value = "auto")]
    pub provider: String,

    /// Optional explicit upstream base URL (overrides `--provider`, ideal for private VPC endpoints).
    #[arg(long)]
    pub upstream: Option<String>,

    /// Target FailureMode server URL for fail-open telemetry emission.
    #[arg(long, default_value = "http://127.0.0.1:4318", env = "FAILUREMODE_URL")]
    pub server: String,

    /// Optional Bearer API key for FailureMode server.
    #[arg(long, env = "FAILUREMODE_API_KEY")]
    pub api_key: Option<String>,

    /// Agent identifier attributed to proxied LLM calls.
    #[arg(long, default_value = "proxied-agent")]
    pub agent_id: String,

    /// Department identifier attributed to proxied LLM calls.
    #[arg(long, default_value = "local", env = "FAILUREMODE_DEPARTMENT")]
    pub department: String,

    /// Opt-in bounded retries (0..=3) on transient upstream HTTP 429/502/503/504 errors.
    #[arg(long, default_value_t = 0)]
    pub self_heal_retries: u32,
}

#[derive(Debug, Clone, Args)]
pub struct CriticArgs {
    /// Tier-2 critic provider (`deterministic | anthropic | gemini | openai`).
    #[arg(long, default_value = "deterministic", env = "FAILUREMODE_CRITIC")]
    pub critic: String,

    /// Model identifier for Gemini or OpenAI-compatible critics.
    #[arg(long, env = "FAILUREMODE_CRITIC_MODEL")]
    pub critic_model: Option<String>,

    /// Custom base URL for Gemini/Vertex or OpenAI-compatible/vLLM/Ollama critic endpoints.
    #[arg(long, env = "FAILUREMODE_CRITIC_URL")]
    pub critic_url: Option<String>,

    /// API key for external or VPC critic endpoints.
    #[arg(long, env = "FAILUREMODE_CRITIC_API_KEY")]
    pub critic_api_key: Option<String>,

    /// Mark the configured critic endpoint as VPC-local (permits Restricted/Critical runs).
    #[arg(long, default_value_t = false)]
    pub critic_vpc_local: bool,
}

#[derive(Debug, Clone, Args)]
pub struct AlertsAndWebArgs {
    /// Generic JSON webhook URL for non-healthy run alerts.
    #[arg(long, env = "FAILUREMODE_WEBHOOK_URL")]
    pub webhook_url: Option<String>,

    /// Combined Slack Incoming Webhook URL for dual-audience Block Kit alerts.
    #[arg(long, env = "FAILUREMODE_SLACK_WEBHOOK_URL")]
    pub slack_webhook_url: Option<String>,

    /// Dedicated Operator-channel Slack Incoming Webhook URL (plain-English caveats & actions).
    #[arg(long, env = "FAILUREMODE_SLACK_OPERATOR_WEBHOOK_URL")]
    pub slack_operator_webhook_url: Option<String>,

    /// Dedicated Engineering-channel Slack Incoming Webhook URL (issue fingerprint, taxonomy, spans).
    #[arg(long, env = "FAILUREMODE_SLACK_ENGINEERING_WEBHOOK_URL")]
    pub slack_engineering_webhook_url: Option<String>,

    /// Slack App Signing Secret for verifying HMAC-SHA256 interactive action callbacks (`POST /v1/webhooks/slack/actions`).
    #[arg(long, env = "FAILUREMODE_SLACK_SIGNING_SECRET")]
    pub slack_signing_secret: Option<String>,

    /// Base dashboard URL linked inside Slack alerts (e.g. `https://failuremode.internal`).
    #[arg(long, env = "FAILUREMODE_DASHBOARD_URL")]
    pub dashboard_url: Option<String>,

    /// Optional filesystem directory overriding embedded dashboard assets.
    #[arg(long)]
    pub web_dir: Option<PathBuf>,

    /// Extra host name this server may be addressed by while it accepts requests without an
    /// API key (repeat the flag, or separate names with commas). Loopback names and IP
    /// addresses are always accepted.
    #[arg(
        long = "allowed-host",
        env = "FAILUREMODE_ALLOWED_HOSTS",
        value_delimiter = ','
    )]
    pub allowed_hosts: Vec<String>,
}

#[derive(Debug, Clone, Args)]
pub struct LocalArgs {
    /// Bind host address.
    #[arg(long, default_value = "127.0.0.1", env = "FAILUREMODE_HOST")]
    pub host: String,

    /// Bind port.
    #[arg(long, default_value_t = 4318, env = "FAILUREMODE_PORT")]
    pub port: u16,

    /// SQLite database path (defaults to `~/.failuremode/state.db`).
    #[arg(long, default_value_t = default_local_db_path(), env = "FAILUREMODE_DB")]
    pub db: String,

    /// Default department identifier attached to local runs.
    #[arg(long, default_value = "local", env = "FAILUREMODE_DEPARTMENT")]
    pub department: String,

    /// Default user identifier attached to local runs.
    #[arg(long, default_value_t = default_user_name(), env = "FAILUREMODE_USER")]
    pub user: String,

    /// Optional central Hub URL to sync redacted runs to (e.g. `http://127.0.0.1:4319`).
    #[arg(long, env = "FAILUREMODE_SYNC_TO")]
    pub sync_to: Option<String>,

    /// Optional Hub `sync`-scoped API key for Local -> Hub uploads.
    #[arg(long, env = "FAILUREMODE_SYNC_API_KEY")]
    pub sync_api_key: Option<String>,

    /// Periodic background sync interval in seconds.
    #[arg(long, default_value_t = 3)]
    pub sync_interval_secs: u64,

    #[command(flatten)]
    pub critic: CriticArgs,

    #[command(flatten)]
    pub alerts_and_web: AlertsAndWebArgs,

    /// Enforce API-key authentication even in local companion mode.
    #[arg(long, default_value_t = false)]
    pub require_auth: bool,

    /// Optional deterministic bootstrap Admin API key.
    #[arg(long, env = "FAILUREMODE_ADMIN_KEY")]
    pub admin_key: Option<String>,

    /// Optional path to TOML config file (defaults to `~/.config/failuremode/config.toml`).
    #[arg(long, env = "FM_CONFIG_PATH")]
    pub config: Option<PathBuf>,

    /// Maximum local run age in days before background retention pruning (`0` disables age pruning).
    #[arg(long, default_value_t = 14, env = "FAILUREMODE_RETENTION_DAYS")]
    pub retention_days: u32,

    /// Maximum SQLite DB size in MiB before oldest-run eviction (`0` disables size cap).
    #[arg(long, default_value_t = 500, env = "FAILUREMODE_MAX_DB_MB")]
    pub max_db_mb: u64,

    /// Bounded capacity of the fail-open background ingestion queue (drop-oldest backpressure).
    #[arg(long, default_value_t = 512)]
    pub ingest_queue_capacity: usize,

    /// Accept `/v1/traces` OTLP requests asynchronously (`202 Accepted`) via the fail-open bounded queue.
    #[arg(long, default_value_t = false)]
    pub otlp_async: bool,

    /// Open the dashboard in your browser once FailureMode is running.
    #[arg(long, default_value_t = false)]
    pub open: bool,

    /// Run this program with the address instead of the system's browser opener. For tests.
    #[arg(long, hide = true, env = "FAILUREMODE_OPEN_WITH")]
    pub open_with: Option<String>,
}

#[derive(Debug, Clone, Args)]
pub struct ServerArgs {
    /// Bind host address.
    #[arg(long, default_value = "0.0.0.0", env = "FAILUREMODE_HOST")]
    pub host: String,

    /// Bind port.
    #[arg(long, default_value_t = 4319, env = "FAILUREMODE_PORT")]
    pub port: u16,

    /// SQLite database path.
    #[arg(long, default_value = "./failuremode-hub.db", env = "FAILUREMODE_DB")]
    pub db: String,

    /// Disable API-key authentication (NOT recommended outside isolated dev environments).
    #[arg(long, default_value_t = false)]
    pub no_auth: bool,

    /// Optional deterministic bootstrap Admin API key.
    #[arg(long, env = "FAILUREMODE_ADMIN_KEY")]
    pub admin_key: Option<String>,

    /// Optional bootstrap `ingest`-scoped API key.
    #[arg(long, env = "FAILUREMODE_INGEST_API_KEY")]
    pub ingest_key: Option<String>,

    /// Optional bootstrap `sync`-scoped API key. Companions send the same value in their own
    /// `FAILUREMODE_SYNC_API_KEY`.
    #[arg(long, env = "FAILUREMODE_SYNC_API_KEY")]
    pub sync_key: Option<String>,

    /// Optional department scope applied to `--ingest-key` and `--sync-key`.
    #[arg(long)]
    pub bootstrap_department: Option<String>,

    #[command(flatten)]
    pub critic: CriticArgs,

    #[command(flatten)]
    pub alerts_and_web: AlertsAndWebArgs,

    /// Maximum Hub run age in days before background pruning (`0` disables age pruning).
    #[arg(long, default_value_t = 90, env = "FAILUREMODE_RETENTION_DAYS")]
    pub retention_days: u32,

    /// Maximum SQLite DB size in MiB before oldest-run eviction (`0` disables size cap).
    #[arg(long, default_value_t = 0, env = "FAILUREMODE_MAX_DB_MB")]
    pub max_db_mb: u64,

    /// Bounded capacity of the fail-open background ingestion queue (drop-oldest backpressure).
    #[arg(long, default_value_t = 1024)]
    pub ingest_queue_capacity: usize,

    /// Accept `/v1/traces` OTLP requests asynchronously (`202 Accepted`) via the fail-open bounded queue.
    #[arg(long, default_value_t = false)]
    pub otlp_async: bool,
}

/// Resolves `~/.failuremode/state.db` via the `HOME` environment variable.
pub fn default_local_db_path() -> String {
    match std::env::var("HOME") {
        Ok(home) if !home.trim().is_empty() => {
            let trimmed = home.trim_end_matches('/');
            format!("{trimmed}/.failuremode/state.db")
        }
        _ => "./.failuremode/state.db".to_string(),
    }
}

/// Expands a leading `~/` in a CLI-provided database path using `HOME`.
pub fn expand_tilde_path(raw: &str) -> String {
    if let Some(rest) = raw.strip_prefix("~/") {
        if let Ok(home) = std::env::var("HOME") {
            let trimmed = home.trim_end_matches('/');
            if !trimmed.is_empty() {
                return format!("{trimmed}/{rest}");
            }
        }
    }
    raw.to_string()
}

const MIN_BOOTSTRAP_KEY_LEN: usize = 20;

const PUBLIC_CRITIC_HOSTS: &[&str] = &[
    "generativelanguage.googleapis.com",
    "api.openai.com",
    "api.anthropic.com",
    "api.x.ai",
];

fn validate_vpc_local_url(provider: &str, url: Option<&str>) -> Result<String> {
    let raw = url
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .with_context(|| {
            format!(
                "--critic-vpc-local for '{provider}' requires an explicit private --critic-url (refusing to mark public provider endpoints as VPC-local)"
            )
        })?;

    let parsed = reqwest::Url::parse(raw)
        .with_context(|| format!("invalid --critic-url '{raw}'"))?;
    let host = parsed
        .host_str()
        .context("--critic-url must include a host")?
        .to_ascii_lowercase();

    if PUBLIC_CRITIC_HOSTS.iter().any(|pub_host| host == *pub_host) {
        bail!(
            "refusing --critic-vpc-local against public provider host '{host}'; supply a private VPC endpoint via --critic-url or omit --critic-vpc-local"
        );
    }

    tracing::info!(
        provider,
        host = %host,
        "Configured VPC-local Tier-2 critic endpoint (operator-asserted private host)"
    );
    Ok(raw.to_string())
}

/// Builds a policy-routed [`CriticWorker`] from CLI arguments.
pub fn build_critic_worker(args: &CriticArgs) -> Result<CriticWorker> {
    let provider = args.critic.trim().to_ascii_lowercase();
    match provider.as_str() {
        "deterministic" | "replay" | "deterministic_replay" => Ok(CriticWorker::deterministic()),
        "gemini" => {
            let api_key = args
                .critic_api_key
                .clone()
                .or_else(|| std::env::var("GEMINI_API_KEY").ok())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .context(
                    "Gemini critic requires --critic-api-key (or FAILUREMODE_CRITIC_API_KEY / GEMINI_API_KEY)",
                )?;
            let model = args
                .critic_model
                .clone()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "gemini-2.5-flash".to_string());

            let gemini = if args.critic_vpc_local {
                let vpc_url = validate_vpc_local_url("gemini", args.critic_url.as_deref())?;
                GeminiProvider::with_base_url(vpc_url, api_key, model, true)
            } else {
                match args
                    .critic_url
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    Some(url) => GeminiProvider::with_base_url(url, api_key, model, false),
                    None => GeminiProvider::new(api_key, model),
                }
            };

            Ok(CriticWorker::new(Arc::new(gemini))
                .with_local_fallback(Arc::new(DeterministicReplayProvider::new())))
        }
        "openai" | "openai_compatible" => {
            let base_url = if args.critic_vpc_local {
                validate_vpc_local_url("openai", args.critic_url.as_deref())?
            } else {
                args.critic_url
                    .clone()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "https://api.openai.com/v1".to_string())
            };
            let api_key = args
                .critic_api_key
                .clone()
                .or_else(|| std::env::var("OPENAI_API_KEY").ok())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            let model = args
                .critic_model
                .clone()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "gpt-4o-mini".to_string());

            let openai =
                OpenAiCompatibleProvider::new(base_url, api_key, model, args.critic_vpc_local);

            Ok(CriticWorker::new(Arc::new(openai))
                .with_local_fallback(Arc::new(DeterministicReplayProvider::new())))
        }
        "anthropic" | "claude" => {
            let api_key = args
                .critic_api_key
                .clone()
                .or_else(|| std::env::var("ANTHROPIC_API_KEY").ok())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .context(
                    "the Anthropic critic needs an API key: pass --critic-api-key or set FAILUREMODE_CRITIC_API_KEY or ANTHROPIC_API_KEY",
                )?;
            let model = args
                .critic_model
                .clone()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| DEFAULT_ANTHROPIC_MODEL.to_string());
            let base_url = if args.critic_vpc_local {
                validate_vpc_local_url("anthropic", args.critic_url.as_deref())?
            } else {
                args.critic_url
                    .clone()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| DEFAULT_ANTHROPIC_BASE_URL.to_string())
            };
            let anthropic =
                AnthropicProvider::new(base_url, api_key, model, args.critic_vpc_local);
            Ok(CriticWorker::new(Arc::new(anthropic))
                .with_local_fallback(Arc::new(DeterministicReplayProvider::new())))
        }
        other => bail!(
            "unsupported --critic provider '{other}'; expected one of: deterministic, anthropic, gemini, openai"
        ),
    }
}

/// Summary of API keys bootstrapped on startup.
#[derive(Debug, Default)]
pub struct BootstrapOutcome {
    /// Set only when a random initial Admin key was generated automatically.
    pub generated_admin_key: Option<String>,
}

/// Bootstraps deterministic or auto-generated API keys idempotently on startup.
pub async fn bootstrap_api_keys(
    store: &dyn Store,
    require_auth: bool,
    admin_key: Option<&str>,
    ingest_key: Option<&str>,
    sync_key: Option<&str>,
    bootstrap_department: Option<&str>,
) -> Result<BootstrapOutcome> {
    let had_existing_keys = !store.list_api_keys(None).await?.is_empty();

    let dept = bootstrap_department
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    if let Some(raw) = admin_key.map(str::trim).filter(|s| !s.is_empty()) {
        ensure_bootstrap_key(store, "bootstrap-admin", raw, None, vec![RoleScope::Admin]).await?;
    }

    if let Some(raw) = ingest_key.map(str::trim).filter(|s| !s.is_empty()) {
        ensure_bootstrap_key(
            store,
            "bootstrap-ingest",
            raw,
            dept.clone(),
            vec![RoleScope::Ingest],
        )
        .await?;
    }

    if let Some(raw) = sync_key.map(str::trim).filter(|s| !s.is_empty()) {
        ensure_bootstrap_key(store, "bootstrap-sync", raw, dept, vec![RoleScope::Sync]).await?;
    }

    let mut outcome = BootstrapOutcome::default();

    if require_auth
        && !had_existing_keys
        && admin_key.map(str::trim).filter(|s| !s.is_empty()).is_none()
    {
        let generated = format!("fm_live_{}", Uuid::new_v4().simple());
        ensure_bootstrap_key(
            store,
            "bootstrap-admin",
            &generated,
            None,
            vec![RoleScope::Admin],
        )
        .await?;
        outcome.generated_admin_key = Some(generated);
    }

    Ok(outcome)
}

async fn ensure_bootstrap_key(
    store: &dyn Store,
    name: &str,
    plaintext: &str,
    department_id: Option<String>,
    scopes: Vec<RoleScope>,
) -> Result<()> {
    if plaintext.len() < MIN_BOOTSTRAP_KEY_LEN {
        bail!(
            "bootstrap API key '{name}' is too short ({} chars); minimum length is {MIN_BOOTSTRAP_KEY_LEN} characters",
            plaintext.len()
        );
    }

    let key_hash = hash_api_key(plaintext);
    if store.find_api_key_by_hash(&key_hash).await?.is_some() {
        return Ok(());
    }

    // Avoid UNIQUE constraint failures if the exact same key hash exists in a revoked state.
    let all_keys = store.list_api_keys(None).await?;
    if all_keys.iter().any(|k| k.key_hash == key_hash) {
        tracing::warn!(
            key_name = name,
            "Bootstrap API key hash already exists in revoked state; skipping re-creation"
        );
        return Ok(());
    }

    let record = ApiKeyRecord {
        id: Uuid::new_v4(),
        name: name.to_string(),
        key_hash,
        department_id: department_id.clone(),
        scopes: scopes.clone(),
        created_at: Utc::now(),
        revoked_at: None,
    };

    store.create_api_key(&record).await?;
    store
        .append_audit_event(
            "system:bootstrap",
            department_id.as_deref(),
            "api_key.bootstrapped",
            "api_key",
            &record.id.to_string(),
            json!({
                "name": record.name,
                "department_id": record.department_id,
                "scopes": record.scopes,
            }),
        )
        .await?;

    Ok(())
}
