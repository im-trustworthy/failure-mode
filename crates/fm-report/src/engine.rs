//! Core [`ReportEngine`] dual-audience report synthesizer.

use chrono::Utc;
use fm_core::{CriticVerdict, MissionContract, RedactedRun, RunReport, Tier1Result, VerdictStatus};

use crate::engineering::{build_engineering_report, collect_failure_codes};
use crate::operator::build_operator_report;

/// Dual-audience report synthesizer producing plain-English operator reports
/// and reproducible diagnostic engineering reports from redacted runs.
///
/// Compile-time security boundary: [`ReportEngine::generate`] exclusively accepts
/// `&RedactedRun` and never accepts `UnredactedRun`.
#[derive(Debug, Default, Clone, Copy)]
pub struct ReportEngine;

impl ReportEngine {
    /// Marks a report as being about a sample run: what happened, and the summary of the
    /// evidence that the engineering forms open with, both start with
    /// [`fm_core::SAMPLE_RUN_LABEL`], so the report says so wherever it is shown or exported.
    /// A personal companion calls this for the sample runs it made itself. A team hub never
    /// does.
    pub fn label_as_sample(report: &mut RunReport) {
        for text in [
            &mut report.operator.what_happened,
            &mut report.engineering.evidence_summary,
        ] {
            if !text.starts_with(fm_core::SAMPLE_RUN_LABEL) {
                *text = format!("{} {}", fm_core::SAMPLE_RUN_LABEL, text).trim_end().to_string();
            }
        }
    }

    /// Takes those words off a report on a run that is not a sample, wherever they came
    /// from. True when the report held them.
    pub fn unlabel_as_sample(report: &mut RunReport) -> bool {
        let mut held = false;
        for text in [
            &mut report.operator.what_happened,
            &mut report.engineering.evidence_summary,
        ] {
            if text.starts_with(fm_core::SAMPLE_RUN_LABEL) {
                *text = fm_core::without_sample_label(text).to_string();
                held = true;
            }
        }
        held
    }

    /// Synthesize a [`RunReport`] combining Tier-1 deterministic/statistical findings
    /// and an optional Tier-2 [`CriticVerdict`].
    pub fn generate(
        run: &RedactedRun,
        contract: Option<&MissionContract>,
        tier1: &Tier1Result,
        critic: Option<&CriticVerdict>,
    ) -> RunReport {
        let status = tier1
            .worst_status()
            .max(critic.map(|c| c.status).unwrap_or(VerdictStatus::Healthy));

        let failure_codes = collect_failure_codes(tier1, critic);
        let operator =
            build_operator_report(run, contract, tier1, critic, status, &failure_codes);
        let engineering =
            build_engineering_report(run, contract, tier1, critic, status, failure_codes);

        RunReport {
            run_id: run.id,
            status,
            operator,
            engineering,
            generated_at: Utc::now(),
        }
    }
}
