//! Technical `EngineeringReport` synthesis for diagnostic incident bundles.

use std::collections::HashSet;

use fm_core::{
    BaselineSnapshot, CriticVerdict, DeploymentMode, EngineeringReport, FailureCode,
    MissionContract, RedactedRun, RedactionSummary, Severity, Span, SpanStatus, Tier1Result,
    VerdictStatus,
};
use serde_json::Value;

/// Synthesize a structured, diagnostic [`EngineeringReport`] from redacted analysis artifacts.
pub(crate) fn build_engineering_report(
    run: &RedactedRun,
    contract: Option<&MissionContract>,
    tier1: &Tier1Result,
    critic: Option<&CriticVerdict>,
    status: VerdictStatus,
    failure_codes: Vec<FailureCode>,
) -> EngineeringReport {
    let severity = compute_severity(tier1, critic, status);
    let confidence = compute_confidence(tier1, critic, status);
    let span_ids = collect_offending_span_ids(tier1, critic);
    let evidence_summary = build_evidence_summary(
        run,
        contract,
        tier1,
        critic,
        &failure_codes,
        &span_ids,
    );

    EngineeringReport {
        failure_codes,
        severity,
        confidence,
        evidence_summary,
        span_ids,
        baseline: tier1.baseline_snapshot.clone(),
        tier1_findings: tier1.findings.clone(),
        critic: critic.cloned(),
        redaction_summary: run.redaction_summary.clone(),
        identity: run.identity.clone(),
    }
}

/// Deduplicated, deterministically ordered union of Tier-1 and Critic failure codes.
pub(crate) fn collect_failure_codes(
    tier1: &Tier1Result,
    critic: Option<&CriticVerdict>,
) -> Vec<FailureCode> {
    let mut seen = HashSet::new();
    let mut codes = Vec::new();

    for finding in &tier1.findings {
        if seen.insert(finding.code) {
            codes.push(finding.code);
        }
    }

    if let Some(c) = critic {
        for &code in &c.failure_codes {
            if seen.insert(code) {
                codes.push(code);
            }
        }
    }

    codes.sort_by_key(|c| failure_code_rank(*c));
    codes
}

fn failure_code_rank(code: FailureCode) -> u8 {
    match code {
        FailureCode::SilentPaginationTruncation => 0,
        FailureCode::SwallowedToolError => 1,
        FailureCode::BaselineVolumeDrop => 2,
        FailureCode::ZeroResultAnomaly => 3,
        FailureCode::ContractInvariantViolation => 4,
        FailureCode::PrematureTermination => 5,
        FailureCode::SemanticConstraintDrift => 6,
        FailureCode::Unknown => 7,
    }
}

fn compute_severity(
    tier1: &Tier1Result,
    critic: Option<&CriticVerdict>,
    status: VerdictStatus,
) -> Severity {
    let mut severity = match status {
        VerdictStatus::Healthy => Severity::Info,
        VerdictStatus::Caveat => Severity::Medium,
        VerdictStatus::SilentFailure => Severity::High,
    };

    for finding in &tier1.findings {
        severity = severity.max(finding.severity);
    }

    if let Some(c) = critic {
        let critic_floor = match c.status {
            VerdictStatus::Healthy => Severity::Info,
            VerdictStatus::Caveat => Severity::Medium,
            VerdictStatus::SilentFailure => Severity::High,
        };
        severity = severity.max(critic_floor);
    }

    severity
}

fn compute_confidence(
    tier1: &Tier1Result,
    critic: Option<&CriticVerdict>,
    status: VerdictStatus,
) -> f64 {
    let mut max_conf: Option<f64> = None;

    for finding in &tier1.findings {
        if finding.confidence.is_finite() {
            let clamped = finding.confidence.clamp(0.0, 1.0);
            max_conf = Some(max_conf.map_or(clamped, |prev| prev.max(clamped)));
        }
    }

    if let Some(c) = critic {
        if c.confidence.is_finite() {
            let clamped = c.confidence.clamp(0.0, 1.0);
            max_conf = Some(max_conf.map_or(clamped, |prev| prev.max(clamped)));
        }
    }

    match max_conf {
        Some(conf) => conf,
        None if status == VerdictStatus::Healthy => 0.95,
        None => 0.50,
    }
}

fn collect_offending_span_ids(
    tier1: &Tier1Result,
    critic: Option<&CriticVerdict>,
) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut ids = Vec::new();

    for finding in &tier1.findings {
        for id in &finding.span_ids {
            let trimmed = id.trim();
            if !trimmed.is_empty() && seen.insert(trimmed.to_string()) {
                ids.push(trimmed.to_string());
            }
        }
    }

    if let Some(c) = critic {
        for id in &c.offending_span_ids {
            let trimmed = id.trim();
            if !trimmed.is_empty() && seen.insert(trimmed.to_string()) {
                ids.push(trimmed.to_string());
            }
        }
    }

    ids
}

fn build_evidence_summary(
    run: &RedactedRun,
    contract: Option<&MissionContract>,
    tier1: &Tier1Result,
    critic: Option<&CriticVerdict>,
    failure_codes: &[FailureCode],
    span_ids: &[String],
) -> String {
    let mut lines = Vec::new();

    // 1. Failure taxonomy codes.
    if failure_codes.is_empty() {
        lines.push("Codes: NONE (healthy)".to_string());
    } else {
        let joined = failure_codes
            .iter()
            .map(|c| c.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        lines.push(format!("Codes: {joined}"));
    }

    // 2. Agent identity.
    let mut id_parts = vec![
        format!("agent={}", run.identity.agent_id),
        format!("dept={}", run.identity.department_id),
        format!("host={}", run.identity.host_id),
        format!("mode={}", deployment_mode_str(run.identity.deployment_mode)),
    ];
    if let Some(model) = run.identity.model.as_deref().filter(|s| !s.trim().is_empty()) {
        id_parts.push(format!("model={model}"));
    }
    if let Some(version) = run
        .identity
        .agent_version
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    {
        id_parts.push(format!("version={version}"));
    }
    lines.push(format!("Identity: {}", id_parts.join(" ")));

    // 3. Offending span IDs and extracted HTTP / tool error codes.
    let error_codes = collect_error_codes(run, tier1, span_ids);
    let spans_part = if span_ids.is_empty() {
        "Spans: none".to_string()
    } else {
        format!("Spans: [{}]", span_ids.join(", "))
    };
    if error_codes.is_empty() {
        lines.push(spans_part);
    } else {
        lines.push(format!("{spans_part} | Errors: {}", error_codes.join(", ")));
    }

    // 4. Statistical baseline delta (when present).
    if let Some(snap) = &tier1.baseline_snapshot {
        lines.push(format!("Baseline: {}", format_baseline_line(snap)));
    }

    // 5. Redaction summary.
    lines.push(format!(
        "Redaction: {}",
        format_redaction_summary(&run.redaction_summary)
    ));

    if let Some(shortened) = fm_core::ShortenedRun::of(&run.attributes) {
        lines.push(format!("Shortened: {}", shortened.plain_sentence()));
    }

    // How much of the run was checked.
    if let Some(coverage) = &tier1.coverage {
        lines.push(format!(
            "Coverage: tool_calls={} inspected={} skipped_workspace={} without_result={} closing_message_captured={} volume_baseline_applied={}",
            coverage.tool_calls,
            coverage.inspected,
            coverage.skipped_workspace,
            coverage.without_result,
            coverage.closing_message_captured,
            coverage.volume_baseline_applied
        ));
        if coverage.too_large_to_keep > 0 {
            lines.push(format!(
                "Not checked: {} outside tool result(s) were too large to keep, so a note stands in their place",
                coverage.too_large_to_keep
            ));
        }
        let quoted = |rules: &[String]| rules.iter().map(|r| format!("\"{r}\"")).collect::<Vec<_>>().join("; ");
        if !coverage.mission_rules_failed.is_empty() {
            lines.push(format!("Mission rules BROKEN: {}", quoted(&coverage.mission_rules_failed)));
        }
        if !coverage.mission_rules_met.is_empty() {
            lines.push(format!("Mission rules MET: {}", quoted(&coverage.mission_rules_met)));
        }
        if !coverage.mission_rules_not_checked.is_empty() {
            lines.push(format!(
                "Mission rules NOT CHECKED: {}",
                coverage
                    .mission_rules_not_checked
                    .iter()
                    .map(|r| format!("\"{r}\""))
                    .collect::<Vec<_>>()
                    .join("; ")
            ));
        }
        for (rule, reason) in &coverage.mission_rule_reasons {
            lines.push(format!("Not checked because: \"{rule}\": {reason}"));
        }
        if let Some(read) = &coverage.answer_items_read {
            lines.push(format!("Items judged: {read}"));
        }
        if let Some(basis) = &coverage.result_count_basis {
            lines.push(format!("Result count judged: {basis}"));
        }
    }

    // 6. Critic provider & diagnosis summary (when critic ran).
    if let Some(c) = critic {
        let diag = c.engineering_diagnosis.trim();
        let diag_display = if diag.is_empty() {
            "no diagnosis provided"
        } else {
            diag
        };
        lines.push(format!(
            "Critic ({}): status={}, confidence={:.2} — {}",
            c.provider,
            verdict_status_str(c.status),
            c.confidence,
            diag_display
        ));
    }

    // Optional contract reference when attached.
    if let Some(c) = contract {
        lines.push(format!(
            "Contract: agent={} dept={} risk={}",
            c.agent_id,
            c.department,
            risk_tier_str(c.risk_tier)
        ));
    }

    lines.join("\n")
}

/// Format a [`BaselineSnapshot`] as a crisp technical delta string, e.g.:
/// `output_item_count: 10 vs median 950.0, MAD=35.0, z=-18.10, n=6`.
pub(crate) fn format_baseline_line(snap: &BaselineSnapshot) -> String {
    let obs = format_metric_value(snap.observed);
    format!(
        "{}: {} vs median {:.1}, MAD={:.1}, z={:.2}, n={}",
        snap.metric, obs, snap.median, snap.mad, snap.modified_z, snap.sample_size
    )
}

/// Format an observed numeric metric cleanly (integers without `.0`, floats to 1 decimal).
pub(crate) fn format_metric_value(value: f64) -> String {
    if !value.is_finite() {
        return "0".to_string();
    }
    if (value - value.round()).abs() < 1e-9 {
        format!("{}", value.round() as i64)
    } else {
        format!("{value:.1}")
    }
}

/// Format a [`RedactionSummary`] as e.g. `2 secrets scrubbed [EVM_PRIVKEY, SEED_PHRASE]`
/// or `0 secrets scrubbed`.
pub(crate) fn format_redaction_summary(summary: &RedactionSummary) -> String {
    let noun = if summary.secrets_scrubbed == 1 {
        "secret"
    } else {
        "secrets"
    };
    let mut base = if summary.secrets_scrubbed > 0 && !summary.categories.is_empty() {
        format!(
            "{} {} scrubbed [{}]",
            summary.secrets_scrubbed,
            noun,
            summary.categories.join(", ")
        )
    } else {
        format!("{} {} scrubbed", summary.secrets_scrubbed, noun)
    };
    if !summary.stages.is_empty() {
        base.push_str(&format!(" (stages: {})", summary.stages.join(", ")));
    }
    if summary.binary_not_stored > 0 {
        base.push_str(&format!(
            "; {} image or other binary {} not stored ({})",
            summary.binary_not_stored,
            if summary.binary_not_stored == 1 { "payload" } else { "payloads" },
            fm_core::plain_size(summary.binary_bytes_not_stored)
        ));
    }
    base
}

fn collect_error_codes(
    run: &RedactedRun,
    tier1: &Tier1Result,
    offending_span_ids: &[String],
) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    let mut push_unique = |item: String| {
        if seen.insert(item.clone()) {
            out.push(item);
        }
    };

    // Inspect offending spans first.
    let offending_set: HashSet<&str> = offending_span_ids.iter().map(String::as_str).collect();
    for span in &run.spans {
        if offending_set.contains(span.id.as_str()) {
            collect_span_error_tags(span, &mut push_unique);
        }
    }

    // Inspect any additional error spans.
    for span in &run.spans {
        if !offending_set.contains(span.id.as_str())
            && (span.status == SpanStatus::Error || span.error.is_some())
        {
            collect_span_error_tags(span, &mut push_unique);
        }
    }

    // Inspect Tier-1 finding evidence for HTTP status lists.
    for finding in &tier1.findings {
        if let Some(Value::Array(statuses)) = finding.evidence.get("http_statuses") {
            for st in statuses {
                if let Some(code) = st.as_u64() {
                    push_unique(format!("HTTP {code}"));
                }
            }
        }
    }

    out
}

fn collect_span_error_tags<F: FnMut(String)>(span: &Span, push: &mut F) {
    if let Some(http_status) = extract_span_http_status(span) {
        if http_status >= 400 {
            push(format!("HTTP {http_status}"));
        }
    }
    if let Some(err) = &span.error {
        if let Some(code) = err.code.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            push(code.to_string());
        }
    }
}

/// Extract an HTTP status code from a span's error, attributes, or structured output.
pub(crate) fn extract_span_http_status(span: &Span) -> Option<u16> {
    if let Some(code) = span.error.as_ref().and_then(|e| e.http_status) {
        return Some(code);
    }
    for key in ["http.response.status_code", "http.status_code"] {
        if let Some(val) = span.attributes.get(key) {
            if let Some(code) = val.as_u64().and_then(|n| u16::try_from(n).ok()) {
                return Some(code);
            }
        }
    }
    if let Some(Value::Object(map)) = &span.output {
        for key in ["http_status", "status_code"] {
            if let Some(code) = map
                .get(key)
                .and_then(Value::as_u64)
                .and_then(|n| u16::try_from(n).ok())
            {
                return Some(code);
            }
        }
    }
    None
}

pub(crate) fn deployment_mode_str(mode: DeploymentMode) -> &'static str {
    match mode {
        DeploymentMode::Local => "local",
        DeploymentMode::Cloud => "cloud",
        DeploymentMode::HubSynced => "hub_synced",
    }
}

pub(crate) fn verdict_status_str(status: VerdictStatus) -> &'static str {
    match status {
        VerdictStatus::Healthy => "healthy",
        VerdictStatus::Caveat => "caveat",
        VerdictStatus::SilentFailure => "silent_failure",
    }
}

pub(crate) fn severity_str(severity: Severity) -> &'static str {
    match severity {
        Severity::Info => "info",
        Severity::Low => "low",
        Severity::Medium => "medium",
        Severity::High => "high",
        Severity::Critical => "critical",
    }
}

fn risk_tier_str(risk: fm_core::RiskTier) -> &'static str {
    match risk {
        fm_core::RiskTier::Low => "low",
        fm_core::RiskTier::Medium => "medium",
        fm_core::RiskTier::High => "high",
        fm_core::RiskTier::Critical => "critical",
    }
}
