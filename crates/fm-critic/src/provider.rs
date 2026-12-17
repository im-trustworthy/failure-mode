use async_trait::async_trait;
use fm_core::{CriticVerdict, MissionContract, RedactedRun, Tier1Result};

use crate::CriticError;

/// Cross-model or deterministic Tier-2 critic provider.
///
/// Compile-time security boundary: all critic providers exclusively accept `&RedactedRun`
/// and never have access to unredacted runs.
#[async_trait]
pub trait CriticProvider: Send + Sync {
    /// Stable identifier for this critic provider (recorded on returned [`CriticVerdict`]).
    fn name(&self) -> &str;

    /// The model this provider asks, when it asks one. Not a secret: shown on the dashboard.
    fn model_name(&self) -> Option<&str> {
        None
    }

    /// Returns `true` if this provider executes strictly inside the customer VPC / local host
    /// and never transmits redacted traces to a public external LLM API.
    fn is_vpc_local(&self) -> bool {
        false
    }

    /// Evaluate a scrubbed run using optional mission contract context and Tier-1 findings.
    async fn evaluate(
        &self,
        run: &RedactedRun,
        contract: Option<&MissionContract>,
        tier1: &Tier1Result,
    ) -> Result<CriticVerdict, CriticError>;
}
