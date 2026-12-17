//! Tier-2 critic (offline rule checker by default, opt-in model providers) and policy-routed orchestrator.
//!
//! Compile-time security boundary: every public API in this crate exclusively accepts
//! [`fm_core::RedactedRun`] and never accepts unredacted runs.

mod anthropic;
mod combine;
mod error;
mod gemini;
mod http;
mod openai;
mod prompt;
mod provider;
mod replay;
mod worker;

pub use anthropic::{
    AnthropicProvider, ANTHROPIC_API_VERSION, DEFAULT_ANTHROPIC_BASE_URL, DEFAULT_ANTHROPIC_MODEL,
};
pub use combine::{
    combine_with_rule_check, contract_rule_verdict, second_look_downgrade, SECOND_LOOK_MIN_CONFIDENCE,
};
pub use error::CriticError;
pub use gemini::GeminiProvider;
pub use openai::OpenAiCompatibleProvider;
pub use prompt::{as_second_look, build_adversarial_prompt, parse_critic_verdict_json};
pub use provider::CriticProvider;
pub use replay::{
    offline_check_for_rule, offline_mission_rule_coverage, offline_rule_capabilities,
    DeterministicReplayProvider, MissionRuleCapability, MissionRuleCoverage,
};
pub use worker::{CriticWorker, CHECK_CONTRACT_RULES_ON_EVERY_RUN};
