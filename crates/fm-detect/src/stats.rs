use fm_core::{
    BaselineSample, BaselineSnapshot, FailureCode, Finding, RedactedRun, RunStatus, Severity,
};
use serde_json::json;

use crate::DetectorConfig;

/// Compute the median of finite values in `values`. Returns `None` if no finite values are present.
pub fn compute_median(values: &[f64]) -> Option<f64> {
    let mut finite: Vec<f64> = values.iter().copied().filter(|v| v.is_finite()).collect();
    if finite.is_empty() {
        return None;
    }
    finite.sort_by(f64::total_cmp);
    let len = finite.len();
    let mid = len / 2;
    let median = if len % 2 == 1 {
        finite[mid]
    } else {
        (finite[mid - 1] + finite[mid]) / 2.0
    };
    if median == 0.0 {
        Some(0.0)
    } else {
        Some(median)
    }
}

/// Compute the Median Absolute Deviation (MAD) around `median`.
/// Always returns a finite, non-negative `f64`.
pub fn compute_mad(values: &[f64], median: f64) -> f64 {
    if !median.is_finite() {
        return 0.0;
    }
    let abs_devs: Vec<f64> = values
        .iter()
        .copied()
        .filter(|v| v.is_finite())
        .map(|v| (v - median).abs())
        .collect();
    compute_median(&abs_devs).unwrap_or(0.0)
}

/// Compute the Iglewicz-Hoaglin modified z-score: `0.6745 * (observed - median) / mad`.
///
/// Guaranteed to NEVER return `NaN` or `Infinity` (so it is always safely JSON-serializable).
/// When `mad == 0.0`:
/// - Returns `0.0` if `(observed - median).abs() < f64::EPSILON`.
/// - Otherwise uses an effective floor `effective_mad = (median.abs() * 0.01).max(1.0)`.
pub fn compute_modified_z(observed: f64, median: f64, mad: f64) -> f64 {
    if !observed.is_finite() || !median.is_finite() || !mad.is_finite() {
        return 0.0;
    }
    let diff = observed - median;
    if diff.abs() < f64::EPSILON {
        return 0.0;
    }

    let floor_mad = (median.abs() * 0.01).max(1.0);
    let effective_mad = if mad <= 0.0 { floor_mad } else { mad };

    let mut z = 0.6745 * diff / effective_mad;
    if !z.is_finite() {
        z = 0.6745 * diff / floor_mad;
    }
    if !z.is_finite() {
        z = if diff.is_sign_negative() { -1e12 } else { 1e12 };
    }
    if z == 0.0 {
        0.0
    } else {
        z
    }
}

/// Evaluate an observed scalar metric against historical samples and construct a `BaselineSnapshot`.
/// Returns `None` if `observed` is non-finite or `history` contains no finite samples.
pub fn evaluate_baseline(
    metric: &str,
    observed: f64,
    history: &[f64],
) -> Option<BaselineSnapshot> {
    if !observed.is_finite() {
        return None;
    }
    let finite_history: Vec<f64> = history.iter().copied().filter(|v| v.is_finite()).collect();
    if finite_history.is_empty() {
        return None;
    }
    let median = compute_median(&finite_history)?;
    let mad = compute_mad(&finite_history, median);
    let modified_z = compute_modified_z(observed, median, mad);

    Some(BaselineSnapshot {
        metric: metric.to_string(),
        observed,
        median,
        mad,
        modified_z,
        sample_size: finite_history.len(),
    })
}

/// Scale confidence smoothly into `[min_conf, max_conf]` based on z-score margin past threshold.
fn scale_confidence(abs_z: f64, threshold: f64, min_conf: f64, max_conf: f64) -> f64 {
    let excess = (abs_z - threshold).max(0.0);
    let span = (max_conf - min_conf).max(0.0);
    let raw = min_conf + span * (1.0 - (-excess / 5.0).exp());
    let rounded = (raw * 1000.0).round() / 1000.0;
    rounded.clamp(min_conf, max_conf)
}

/// Evaluate rolling median + MAD statistical drift for `output_item_count`, `tool_call_count`,
/// and `duration_ms`.
pub(crate) fn detect_baseline_drift(
    run: &RedactedRun,
    observed_output_count: Option<u64>,
    baseline: &[BaselineSample],
    config: &DetectorConfig,
) -> (Option<BaselineSnapshot>, Vec<Finding>) {
    let min_samples = config.min_baseline_samples.max(1);
    if baseline.len() < min_samples {
        return (None, Vec::new());
    }

    let output_history: Vec<f64> = baseline
        .iter()
        .filter_map(|s| s.output_item_count.map(|v| v as f64))
        .collect();
    let tool_history: Vec<f64> = baseline.iter().map(|s| s.tool_call_count as f64).collect();
    let duration_history: Vec<f64> = baseline
        .iter()
        .map(|s| s.duration_ms.max(0) as f64)
        .collect();

    let output_snapshot = match observed_output_count {
        Some(obs) if output_history.len() >= min_samples => {
            evaluate_baseline("output_item_count", obs as f64, &output_history)
        }
        _ => None,
    };

    let tool_snapshot = if tool_history.len() >= min_samples {
        evaluate_baseline("tool_call_count", run.tool_call_count() as f64, &tool_history)
    } else {
        None
    };

    let duration_snapshot = if duration_history.len() >= min_samples {
        evaluate_baseline("duration_ms", run.duration_ms() as f64, &duration_history)
    } else {
        None
    };

    let primary_snapshot = output_snapshot
        .clone()
        .or_else(|| tool_snapshot.clone())
        .or_else(|| duration_snapshot.clone());

    let mut findings = Vec::new();

    if let Some(snap) = &output_snapshot {
        if snap.modified_z <= -config.z_score_threshold
            && snap.median > 0.0
            && snap.observed <= snap.median * config.drop_ratio_threshold
        {
            let severity = if snap.observed <= snap.median * 0.15 {
                Severity::Critical
            } else {
                Severity::High
            };
            let confidence =
                scale_confidence(snap.modified_z.abs(), config.z_score_threshold, 0.80, 0.99);
            let drop_pct = ((snap.median - snap.observed) / snap.median * 100.0).clamp(0.0, 100.0);

            findings.push(Finding {
                code: FailureCode::BaselineVolumeDrop,
                severity,
                confidence,
                message: format!(
                    "Output volume dropped {:.1}% below baseline median ({} vs median {:.1}, modified z={:.2}, n={})",
                    drop_pct, snap.observed as u64, snap.median, snap.modified_z, snap.sample_size
                ),
                span_ids: Vec::new(),
                evidence: json!({
                    "metric": snap.metric,
                    "observed": snap.observed,
                    "median": snap.median,
                    "mad": snap.mad,
                    "modified_z": snap.modified_z,
                    "sample_size": snap.sample_size,
                    "drop_pct": drop_pct,
                }),
            });
        }
    }

    if let Some(snap) = &tool_snapshot {
        if run.status == RunStatus::Ok
            && snap.modified_z <= -config.z_score_threshold
            && snap.median >= 3.0
            && snap.observed <= snap.median * 0.35
        {
            let confidence =
                scale_confidence(snap.modified_z.abs(), config.z_score_threshold, 0.75, 0.95);
            let drop_pct = ((snap.median - snap.observed) / snap.median * 100.0).clamp(0.0, 100.0);

            let mut evidence = serde_json::Map::new();
            evidence.insert("metric".to_string(), json!(snap.metric));
            evidence.insert("observed".to_string(), json!(snap.observed));
            evidence.insert("median".to_string(), json!(snap.median));
            evidence.insert("mad".to_string(), json!(snap.mad));
            evidence.insert("modified_z".to_string(), json!(snap.modified_z));
            evidence.insert("sample_size".to_string(), json!(snap.sample_size));
            evidence.insert("drop_pct".to_string(), json!(drop_pct));
            if let Some(dur) = &duration_snapshot {
                evidence.insert("duration_ms_observed".to_string(), json!(dur.observed));
                evidence.insert("duration_ms_median".to_string(), json!(dur.median));
                evidence.insert("duration_ms_modified_z".to_string(), json!(dur.modified_z));
            }

            findings.push(Finding {
                code: FailureCode::PrematureTermination,
                severity: Severity::Medium,
                confidence,
                message: format!(
                    "Run completed OK with sharply fewer tool calls than baseline ({} vs median {:.1}, modified z={:.2}, n={})",
                    snap.observed as u64, snap.median, snap.modified_z, snap.sample_size
                ),
                span_ids: Vec::new(),
                evidence: serde_json::Value::Object(evidence),
            });
        }
    }

    (primary_snapshot, findings)
}
