//! Zero-code capture adapters for FailureMode:
//!
//! - [`mcp_wrap`]: Transparent, fail-open stdio JSON-RPC wrapper for MCP servers (`failuremode wrap`).
//! - [`claude_hook`]: Sub-20ms fail-open Claude Code hook adapter (`failuremode hook`) and
//!   reversible config installers (`failuremode connect claude` / `mcp`).
//! - [`llm_proxy`]: One-env-var streaming, fail-open reverse proxy (`failuremode proxy`) for
//!   xAI (Grok), Anthropic, OpenAI, and custom VPC LLM endpoints.
//!
//! **Security invariant:** every adapter scrubs captured payloads via [`fm_redact::Redactor`]
//! (`RedactionStage::Edge`) *before* transmitting over HTTP or writing temporary session state.

pub mod claude_hook;
pub mod claude_settings;
pub mod emitter;
pub mod llm_proxy;
pub mod mcp_http;
pub mod mcp_wrap;
pub mod pause;
pub mod private_fs;

pub use emitter::{CaptureConfig, CaptureEmitter, EdgeScrubbedPayload};
