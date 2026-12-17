//! FailureMode HTTP server & local companion library (`failuremode` binary).
//!
//! Exposes the full Axum router, authentication & tenant-isolation extractors,
//! redact-first ingest pipeline, durable Local -> Hub sync worker, webhook alert
//! dispatcher, embedded web dashboard asset server, and CLI configuration builders.

pub mod assets;
pub mod auth;
pub mod capture_pause;
pub mod cli;
pub mod config;
pub mod daemon;
pub mod doctor;
pub mod error;
pub mod inbox;
pub mod ingest_queue;
pub mod kept_runs;
pub mod lifecycle;
pub mod linear;
pub mod mcp_server;
pub mod mcp_setup;
pub mod open;
pub mod pipeline;
pub mod routes;
pub mod sample_runs;
mod scrub_admin;
pub mod state;
pub mod strip_stored;
pub mod sync;
pub mod triage;
pub mod updater;
pub mod webhook;

pub use auth::AuthContext;
pub use cli::{
    bootstrap_api_keys, build_critic_worker, expand_tilde_path, BootstrapOutcome, Cli, Commands,
    DoctorArgs, InstallArgs, LocalArgs, McpArgs, ReplayArgs, ServerArgs, UninstallArgs,
    UpdateArgs,
};
pub use config::FileConfig;
pub use error::ApiError;
pub use ingest_queue::{IngestQueue, QueuedRunItem, DEFAULT_INGEST_QUEUE_CAPACITY};
pub use pipeline::{analyze_and_store, normalize_run_identity};
pub use routes::build_router;
pub use state::{AppState, ServerMode, SyncConfig, WebhookConfig};
pub use sync::{flush_outbox_once, spawn_sync_loop, SyncFlushReport};
