use std::sync::Arc;

use fm_core::{CriticVerdict, DataClassification, MissionContract, RedactedRun, Tier1Result};

use crate::{CriticError, CriticProvider, DeterministicReplayProvider};

/// Whether the built-in rule check runs on every run that has a mission contract.
///
/// The rule check reads the run against the contract's written rules on this machine and
/// calls no model, so it costs nothing to run every time. A contract's critic policy
/// (`on_flag_only`, `sample_pct`, `always`, `never`) decides only when the configured
/// critic is asked, which matters when that critic is a model. Set this to `false` to go
/// back to checking the rules only when the policy asks for the critic.
pub const CHECK_CONTRACT_RULES_ON_EVERY_RUN: bool = true;

/// Policy-routed async Tier-2 critic orchestrator.
///
/// Enforces [`DataClassification`] egress rules so `Restricted` and `Critical` runs
/// are never sent to a public external LLM provider.
pub struct CriticWorker {
    primary: Arc<dyn CriticProvider>,
    local_fallback: Option<Arc<dyn CriticProvider>>,
}

impl CriticWorker {
    /// Construct a critic worker backed by the given primary provider.
    pub fn new(primary: Arc<dyn CriticProvider>) -> Self {
        Self {
            primary,
            local_fallback: None,
        }
    }

    /// Construct a fully offline critic worker using [`DeterministicReplayProvider`].
    pub fn deterministic() -> Self {
        Self::new(Arc::new(DeterministicReplayProvider::new()))
    }

    /// Attach a VPC-local fallback provider used when policy forbids routing a run
    /// to a non-VPC primary provider.
    pub fn with_local_fallback(mut self, fallback: Arc<dyn CriticProvider>) -> Self {
        self.local_fallback = Some(fallback);
        self
    }

    pub fn primary(&self) -> &Arc<dyn CriticProvider> {
        &self.primary
    }

    pub fn local_fallback(&self) -> Option<&Arc<dyn CriticProvider>> {
        self.local_fallback.as_ref()
    }

    /// Evaluate the run with the configured critic when Tier-1 requested escalation
    /// (`tier1.should_escalate_to_critic`).
    ///
    /// When escalation is not required, the configured critic is not asked. A run that has
    /// a mission contract still gets the built-in rule check, which calls no model (see
    /// [`CHECK_CONTRACT_RULES_ON_EVERY_RUN`]). A run with no contract returns `Ok(None)`.
    pub async fn evaluate_if_needed(
        &self,
        run: &RedactedRun,
        contract: Option<&MissionContract>,
        tier1: &Tier1Result,
    ) -> Result<Option<CriticVerdict>, CriticError> {
        if tier1.should_escalate_to_critic {
            // A model critic adds to the rule check; it does not replace it (see combine.rs).
            let verdict = self.evaluate(run, contract, tier1).await;
            return self
                .with_contract_rules(verdict, run, contract, tier1)
                .await
                .map(Some);
        }
        if CHECK_CONTRACT_RULES_ON_EVERY_RUN && contract.is_some() {
            // When the configured critic is the rule checker itself, it is the one to ask.
            let rule_check = DeterministicReplayProvider::new();
            let verdict = if self.primary.name() == rule_check.name() {
                self.primary.evaluate(run, contract, tier1).await
            } else {
                rule_check.evaluate(run, contract, tier1).await
            };
            return verdict.map(Some);
        }
        Ok(None)
    }

    /// Evaluate the run through the policy-approved critic provider.
    ///
    /// When the mission contract classifies data as [`DataClassification::Restricted`] or
    /// [`DataClassification::Critical`] and the primary provider is not VPC-local:
    /// - Routes to `local_fallback` if configured and `local_fallback.is_vpc_local() == true`.
    /// - Otherwise returns [`CriticError::PolicyBlocked`].
    pub async fn evaluate(
        &self,
        run: &RedactedRun,
        contract: Option<&MissionContract>,
        tier1: &Tier1Result,
    ) -> Result<CriticVerdict, CriticError> {
        let provider = self.select_provider(contract)?;
        provider.evaluate(run, contract, tier1).await
    }

    fn select_provider(
        &self,
        contract: Option<&MissionContract>,
    ) -> Result<&Arc<dyn CriticProvider>, CriticError> {
        let classification = contract
            .map(|c| c.data_classification)
            .unwrap_or(DataClassification::Standard);

        let requires_vpc_local = matches!(
            classification,
            DataClassification::Restricted | DataClassification::Critical
        );

        if requires_vpc_local && !self.primary.is_vpc_local() {
            if let Some(fallback) = &self.local_fallback {
                if fallback.is_vpc_local() {
                    tracing::info!(
                        primary = self.primary.name(),
                        fallback = fallback.name(),
                        classification = ?classification,
                        "Routing restricted/critical run to VPC-local fallback critic provider"
                    );
                    return Ok(fallback);
                }
            }

            return Err(CriticError::PolicyBlocked(format!(
                "data classification {:?} forbids egress to non-VPC provider '{}' and no VPC-local fallback is configured",
                classification,
                self.primary.name()
            )));
        }

        Ok(&self.primary)
    }
}
