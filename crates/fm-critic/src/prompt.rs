use std::fmt::Write as _;

use fm_core::{
    CriticVerdict, DeploymentMode, FailureCode, MissionContract, RedactedRun, Span, SpanKind,
    SpanStatus, Tier1Result, VerdictStatus,
};
use serde::Deserialize;

use crate::CriticError;

const MAX_SPAN_IO_BYTES: usize = 8_192;
const MAX_FINAL_OUTPUT_BYTES: usize = 16_384;

/// System prompt every model-backed critic sends, so they all judge the same way.
pub(crate) const CRITIC_SYSTEM_PROMPT: &str = "You are an independent cross-model adversarial silent-failure critic auditing AI agent runs. Always respond with ONLY a valid JSON object conforming to the requested schema.";

/// JSON Schema of the verdict described in the prompt's "Required Output Schema" section,
/// for providers that can hold the model's answer to a schema.
pub(crate) fn critic_verdict_json_schema() -> serde_json::Value {
    serde_json::json!({
        "type": "object",
        "properties": {
            "status": {"type": "string", "enum": ["healthy", "caveat", "silent_failure"]},
            "failure_codes": {
                "type": "array",
                "items": {
                    "type": "string",
                    "enum": [
                        "SILENT_PAGINATION_TRUNCATION",
                        "SWALLOWED_TOOL_ERROR",
                        "BASELINE_VOLUME_DROP",
                        "SEMANTIC_CONSTRAINT_DRIFT",
                        "CONTRACT_INVARIANT_VIOLATION",
                        "ZERO_RESULT_ANOMALY",
                        "PREMATURE_TERMINATION",
                        "UNKNOWN"
                    ]
                }
            },
            "confidence": {"type": "number"},
            "operator_summary": {"type": "string"},
            "engineering_diagnosis": {"type": "string"},
            "offending_span_ids": {"type": "array", "items": {"type": "string"}}
        },
        "required": [
            "status",
            "failure_codes",
            "confidence",
            "operator_summary",
            "engineering_diagnosis",
            "offending_span_ids"
        ],
        "additionalProperties": false
    })
}

tokio::task_local! {
    static SECOND_LOOK: bool;
}

/// Runs `ask` as a second look: the prompt built inside it also asks the model to say
/// whether each rule finding is a real hidden failure or a wrong flag.
pub async fn as_second_look<F: std::future::Future>(ask: F) -> F::Output {
    SECOND_LOOK.scope(true, ask).await
}

fn is_second_look() -> bool {
    SECOND_LOOK.try_with(|on| *on).unwrap_or(false)
}

const SECOND_LOOK_INSTRUCTIONS: &str = "## Second look\nThe rule findings above come from fixed rules that cannot read intent, and they are sometimes wrong. For each finding, decide from the run itself whether it is a real hidden failure: something went wrong or was left out, and the final output passes the result on as if it were whole. It is a wrong flag when the final output does not depend on the result in question, when the agent only sampled a list it never claimed to cover, when a later step made up for the problem, or when the final output says plainly what was missed. Answer \"healthy\" only when you are confident that every finding is a wrong flag and you found no other hidden failure; say why in operator_summary, in one or two plain sentences a non-engineer can read. When you cannot tell, answer \"caveat\". When any finding is real, answer \"silent_failure\".";

/// Build a structured cross-model adversarial review prompt strictly from redacted inputs.
///
/// Compile-time security boundary: accepts only `&RedactedRun`.
pub fn build_adversarial_prompt(
    run: &RedactedRun,
    contract: Option<&MissionContract>,
    tier1: &Tier1Result,
) -> String {
    let mut prompt = String::with_capacity(4096);

    let _ = writeln!(
        prompt,
        "You are an independent cross-model adversarial silent-failure critic auditing a completed AI agent run."
    );
    let _ = writeln!(
        prompt,
        "Do NOT assume the agent succeeded just because its run status is ok. Actively check for silent pagination truncation, swallowed tool errors, statistical volume drops, contract invariant violations, zero-result anomalies, premature termination, and semantic constraint drift (where the agent silently missed or loosened a mission constraint)."
    );
    let _ = writeln!(
        prompt,
        "Mission text and extra sections are additional constraints. They are not the list of failures to look for. Audit the entire run, including every tool result, page, hidden error, volume change, and the final output. Flag a silent failure even when the mission never mentioned it."
    );
    let _ = writeln!(
        prompt,
        "Note: Sensitive values have been scrubbed prior to review (e.g. [REDACTED:...]); redaction placeholders are expected security markers and are NOT agent failures."
    );
    let _ = writeln!(
        prompt,
        "Note: FailureMode keeps text only. \"[Not stored: ...]\" stands where an image, another binary payload or a result too large to keep was left out; the size it gives is the original size. These notes were written by FailureMode, not by the agent or a tool, and are NOT agent failures. Do not judge content you cannot see.\n"
    );

    // 1. Mission Statement & Contract
    let contract_mission = contract
        .map(|c| c.mission.trim())
        .filter(|m| !m.is_empty());
    let override_mission = run
        .mission_override
        .as_deref()
        .map(str::trim)
        .filter(|m| !m.is_empty());

    let primary_mission = contract_mission
        .or(override_mission)
        .unwrap_or("Not specified");

    let _ = writeln!(prompt, "## Mission Statement");
    let _ = writeln!(prompt, "Mission: {primary_mission}");
    if let (Some(cm), Some(om)) = (contract_mission, override_mission) {
        if cm != om {
            let _ = writeln!(prompt, "Run Mission Override: {om}");
        }
    }
    if let Some(c) = contract {
        let _ = writeln!(prompt, "Contract Department: {}", c.department);
        let _ = writeln!(prompt, "Risk Tier: {:?}", c.strictest_risk_tier());
        if !c.clauses.is_empty() {
            let _ = writeln!(prompt, "Additional mission sections:");
            for clause in &c.clauses {
                let name = if clause.name.trim().is_empty() {
                    "section"
                } else {
                    clause.name.trim()
                };
                let _ = writeln!(
                    prompt,
                    "- {name} (risk {:?}): {}",
                    clause.risk_tier,
                    clause.instructions.trim()
                );
            }
        }
        let _ = writeln!(prompt, "Data Classification: {:?}", c.data_classification);
        let invariants_json =
            serde_json::to_string(&c.invariants).unwrap_or_else(|_| "{}".to_string());
        let _ = writeln!(prompt, "Contract Invariants: {invariants_json}");
    }
    let _ = writeln!(prompt);

    // 2. Agent Identity & Run Metadata
    let _ = writeln!(prompt, "## Agent Identity");
    let _ = writeln!(prompt, "- run_id: {}", run.id);
    let _ = writeln!(prompt, "- agent_id: {}", run.identity.agent_id);
    let _ = writeln!(prompt, "- department_id: {}", run.identity.department_id);
    let _ = writeln!(prompt, "- host_id: {}", run.identity.host_id);
    let _ = writeln!(
        prompt,
        "- deployment_mode: {}",
        format_deployment_mode(run.identity.deployment_mode)
    );
    let _ = writeln!(
        prompt,
        "- model: {}",
        run.identity.model.as_deref().unwrap_or("unspecified")
    );
    let _ = writeln!(
        prompt,
        "- agent_version: {}",
        run.identity
            .agent_version
            .as_deref()
            .unwrap_or("unspecified")
    );
    let _ = writeln!(prompt, "- run_status: {:?}", run.status);
    let _ = writeln!(prompt, "- duration_ms: {}", run.duration_ms());
    let _ = writeln!(prompt, "- tool_call_count: {}", run.tool_call_count());
    let _ = writeln!(
        prompt,
        "- redaction_summary: secrets_scrubbed={}, categories={:?}",
        run.redaction_summary.secrets_scrubbed, run.redaction_summary.categories
    );
    let _ = writeln!(prompt);

    // 3. Statistical Baseline Summary
    let _ = writeln!(prompt, "## Statistical Baseline Summary");
    if let Some(snap) = &tier1.baseline_snapshot {
        let _ = writeln!(prompt, "- metric: {}", snap.metric);
        let _ = writeln!(prompt, "- observed: {:.4}", snap.observed);
        let _ = writeln!(prompt, "- median: {:.4}", snap.median);
        let _ = writeln!(prompt, "- mad: {:.4}", snap.mad);
        let _ = writeln!(prompt, "- modified_z: {:.4}", snap.modified_z);
        let _ = writeln!(prompt, "- sample_size: {}", snap.sample_size);
    } else {
        let _ = writeln!(prompt, "No historical statistical baseline available.");
    }
    let _ = writeln!(prompt);

    // 4. Tier-1 Findings
    let _ = writeln!(prompt, "## Tier-1 Deterministic & Statistical Findings");
    if tier1.findings.is_empty() {
        let _ = writeln!(
            prompt,
            "None (Tier-1 reported 0 findings. Still inspect carefully for semantic constraint drift or subtle silent failures.)"
        );
    } else {
        for (idx, finding) in tier1.findings.iter().enumerate() {
            let evidence = truncate_utf8(
                &serde_json::to_string(&finding.evidence).unwrap_or_else(|_| "null".to_string()),
                2_048,
            );
            let _ = writeln!(
                prompt,
                "{}. code={} severity={:?} confidence={:.2} span_ids={:?}",
                idx + 1,
                finding.code.as_str(),
                finding.severity,
                finding.confidence,
                finding.span_ids
            );
            let _ = writeln!(prompt, "   message: {}", finding.message);
            let _ = writeln!(prompt, "   evidence: {evidence}");
        }
    }
    let _ = writeln!(prompt);

    // 5. Chronological Redacted Tool-I/O Span Timeline
    let _ = writeln!(prompt, "## Chronological Redacted Span Timeline");
    if run.spans.is_empty() {
        let _ = writeln!(prompt, "No spans recorded.");
    } else {
        let mut sorted_spans: Vec<&Span> = run.spans.iter().collect();
        sorted_spans.sort_by_key(|s| s.started_at);

        for (idx, span) in sorted_spans.iter().enumerate() {
            let duration_ms = (span.ended_at - span.started_at).num_milliseconds().max(0);
            let _ = writeln!(
                prompt,
                "{}. [span_id={}] name={} kind={} status={} started_at={} duration_ms={}",
                idx + 1,
                span.id,
                span.name,
                format_span_kind(span.kind),
                format_span_status(span.status),
                span.started_at.to_rfc3339(),
                duration_ms
            );
            if let Some(input) = &span.input {
                let serialized = truncate_utf8(
                    &serde_json::to_string(input).unwrap_or_else(|_| "null".to_string()),
                    MAX_SPAN_IO_BYTES,
                );
                let _ = writeln!(prompt, "   input: {serialized}");
            }
            if let Some(output) = &span.output {
                let serialized = truncate_utf8(
                    &serde_json::to_string(output).unwrap_or_else(|_| "null".to_string()),
                    MAX_SPAN_IO_BYTES,
                );
                let _ = writeln!(prompt, "   output: {serialized}");
            }
            if let Some(err) = &span.error {
                let _ = writeln!(
                    prompt,
                    "   error: message={:?} code={:?} http_status={:?}",
                    err.message, err.code, err.http_status
                );
            }
        }
    }
    let _ = writeln!(prompt);

    // 6. Final Output
    let _ = writeln!(prompt, "## Final Output");
    match run.output_item_count {
        Some(count) => {
            let _ = writeln!(prompt, "output_item_count: {count}");
        }
        None => {
            let _ = writeln!(prompt, "output_item_count: unspecified");
        }
    }
    let final_output_str = truncate_utf8(
        &serde_json::to_string_pretty(&run.final_output).unwrap_or_else(|_| "null".to_string()),
        MAX_FINAL_OUTPUT_BYTES,
    );
    let _ = writeln!(prompt, "final_output:\n{final_output_str}\n");

    if is_second_look() && !tier1.findings.is_empty() {
        let _ = writeln!(prompt, "{SECOND_LOOK_INSTRUCTIONS}\n");
    }

    // 7. Required JSON Output Schema Instructions
    let _ = writeln!(prompt, "## Required Output Schema");
    let _ = writeln!(
        prompt,
        "Respond with ONLY a single valid JSON object (no surrounding commentary) matching this exact schema:"
    );
    let _ = writeln!(prompt, "{{");
    let _ = writeln!(
        prompt,
        "  \"status\": \"healthy\" | \"caveat\" | \"silent_failure\","
    );
    let _ = writeln!(
        prompt,
        "  \"failure_codes\": [\"SILENT_PAGINATION_TRUNCATION\" | \"SWALLOWED_TOOL_ERROR\" | \"BASELINE_VOLUME_DROP\" | \"SEMANTIC_CONSTRAINT_DRIFT\" | \"CONTRACT_INVARIANT_VIOLATION\" | \"ZERO_RESULT_ANOMALY\" | \"PREMATURE_TERMINATION\" | \"UNKNOWN\"],"
    );
    let _ = writeln!(prompt, "  \"confidence\": 0.0..1.0,");
    let _ = writeln!(
        prompt,
        "  \"operator_summary\": \"Concise plain-English explanation for non-technical operators\","
    );
    let _ = writeln!(
        prompt,
        "  \"engineering_diagnosis\": \"Technical root-cause diagnosis referencing specific fields, values, and span IDs\","
    );
    let _ = writeln!(
        prompt,
        "  \"offending_span_ids\": [\"span-id-1\", \"span-id-2\"]"
    );
    let _ = writeln!(prompt, "}}");

    prompt
}

#[derive(Debug, Deserialize)]
struct RawCriticVerdict {
    status: VerdictStatus,
    #[serde(default)]
    failure_codes: Vec<FailureCode>,
    confidence: f64,
    operator_summary: String,
    engineering_diagnosis: String,
    #[serde(default)]
    offending_span_ids: Vec<String>,
}

/// Extract and parse a JSON [`CriticVerdict`] from raw LLM text output.
///
/// Handles plain JSON objects, markdown code fences (```` ```json ... ``` ````),
/// and brief leading/trailing commentary around a JSON object.
pub fn parse_critic_verdict_json(raw: &str, provider: &str) -> Result<CriticVerdict, CriticError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(CriticError::Parse("empty critic response".to_string()));
    }

    let parsed = try_parse_verdict(trimmed).or_else(|direct_err| {
        if let Some(fenced) = extract_markdown_fence(trimmed) {
            if let Ok(verdict) = try_parse_verdict(fenced) {
                return Ok(verdict);
            }
        }
        if let Some(extracted) = extract_json_object_bounds(trimmed) {
            if let Ok(verdict) = try_parse_verdict(extracted) {
                return Ok(verdict);
            }
        }
        Err(direct_err)
    })?;

    if !parsed.confidence.is_finite() {
        return Err(CriticError::Parse(
            "critic verdict confidence must be a finite number".to_string(),
        ));
    }

    let mut failure_codes = Vec::with_capacity(parsed.failure_codes.len());
    for code in parsed.failure_codes {
        if !failure_codes.contains(&code) {
            failure_codes.push(code);
        }
    }

    let mut offending_span_ids = Vec::with_capacity(parsed.offending_span_ids.len());
    for span_id in parsed.offending_span_ids {
        let trimmed_id = span_id.trim();
        if !trimmed_id.is_empty() && !offending_span_ids.iter().any(|s| s == trimmed_id) {
            offending_span_ids.push(trimmed_id.to_string());
        }
    }

    Ok(CriticVerdict {
        status: parsed.status,
        failure_codes,
        confidence: parsed.confidence.clamp(0.0, 1.0),
        operator_summary: parsed.operator_summary,
        engineering_diagnosis: parsed.engineering_diagnosis,
        offending_span_ids,
        provider: provider.to_string(),
    })
}

fn try_parse_verdict(candidate: &str) -> Result<RawCriticVerdict, CriticError> {
    serde_json::from_str::<RawCriticVerdict>(candidate)
        .map_err(|e| CriticError::Parse(format!("invalid critic verdict JSON: {e}")))
}

fn extract_markdown_fence(text: &str) -> Option<&str> {
    let open_idx = text.find("```")?;
    let after_open = &text[open_idx + 3..];

    // Skip optional language identifier on the opening fence line (e.g. "json\n" or "JSON\r\n").
    let nl_idx = after_open.find('\n')?;
    let lang_header = after_open[..nl_idx].trim();
    // Only treat the first line as a fence header if it doesn't look like JSON itself.
    let content_start = if lang_header.starts_with('{') {
        0
    } else {
        nl_idx + 1
    };

    let body = &after_open[content_start..];
    let close_idx = body.rfind("```")?;
    Some(body[..close_idx].trim())
}

fn extract_json_object_bounds(text: &str) -> Option<&str> {
    let start = text.find('{')?;
    let end = text.rfind('}')?;
    if end > start {
        Some(text[start..=end].trim())
    } else {
        None
    }
}

fn truncate_utf8(input: &str, max_bytes: usize) -> String {
    if input.len() <= max_bytes {
        return input.to_string();
    }
    let cut = input
        .char_indices()
        .take_while(|(idx, _)| *idx <= max_bytes)
        .last()
        .map(|(idx, _)| idx)
        .unwrap_or(0);
    format!("{}...(truncated)", &input[..cut])
}

fn format_deployment_mode(mode: DeploymentMode) -> &'static str {
    match mode {
        DeploymentMode::Local => "local",
        DeploymentMode::Cloud => "cloud",
        DeploymentMode::HubSynced => "hub_synced",
    }
}

fn format_span_kind(kind: SpanKind) -> &'static str {
    match kind {
        SpanKind::Llm => "llm",
        SpanKind::Tool => "tool",
        SpanKind::Http => "http",
        SpanKind::Internal => "internal",
        SpanKind::Other => "other",
    }
}

fn format_span_status(status: SpanStatus) -> &'static str {
    match status {
        SpanStatus::Ok => "ok",
        SpanStatus::Error => "error",
        SpanStatus::Unset => "unset",
    }
}
