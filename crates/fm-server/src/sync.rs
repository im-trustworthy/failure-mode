use std::collections::BTreeMap;
use std::time::Duration;

use fm_core::{SyncBatch, SyncBundle};
use serde::{Deserialize, Serialize};
use tokio::task::JoinHandle;
use tokio::time::MissedTickBehavior;
use uuid::Uuid;

use crate::state::{AppState, ProblemKind};

const OUTBOX_BATCH_LIMIT: u32 = 50;

/// Result summary of a single Local -> Hub outbox flush attempt.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncFlushReport {
    pub attempted: usize,
    pub synced: usize,
    pub failed: usize,
}

/// Flushes up to 50 pending redacted bundles from the local SQLite outbox to the Hub.
///
/// Bundles are grouped by `department_id` so department-scoped `Sync` API keys work cleanly.
/// Network errors or non-2xx responses leave items durably queued in SQLite with recorded
/// attempt counts and error diagnostics for automatic retry.
pub async fn flush_outbox_once(state: &AppState) -> Result<SyncFlushReport, anyhow::Error> {
    let Some(sync_cfg) = &state.sync_config else {
        return Ok(SyncFlushReport::default());
    };

    let items = state.store.list_pending_outbox(OUTBOX_BATCH_LIMIT).await?;
    if items.is_empty() {
        return Ok(SyncFlushReport::default());
    }

    let mut report = SyncFlushReport {
        attempted: items.len(),
        synced: 0,
        failed: 0,
    };

    // Group deserialized bundles by department_id to honor department-scoped Hub sync keys.
    let mut by_department: BTreeMap<String, Vec<(Uuid, SyncBundle, usize)>> = BTreeMap::new();

    for item in items {
        match serde_json::from_str::<SyncBundle>(&item.payload_json) {
            Ok(mut bundle) => {
                let size = prepare_for_hub(&mut bundle, item.payload_json.len());
                let dept = bundle.analyzed.run.identity.department_id.clone();
                by_department.entry(dept).or_default().push((item.id, bundle, size));
            }
            Err(err) => {
                let msg = format!("failed to deserialize outbox SyncBundle: {err}");
                tracing::warn!(outbox_id = %item.id, error = %msg, "Recording corrupt outbox item failure");
                state.report_problem(
                    ProblemKind::HubSync,
                    "A saved run could not be read back for sync",
                );
                record_outbox_failure(state, item.id, &msg).await;
                report.failed += 1;
            }
        }
    }

    let endpoint = format!("{}/v1/sync/batch", sync_cfg.hub_url.trim_end_matches('/'));

    // The hub refuses a request over its size limit, so each department's runs go in as
    // many requests as it takes to keep every one under [`SYNC_BATCH_BYTES`].
    let mut batches: Vec<(String, Vec<(Uuid, SyncBundle)>)> = Vec::new();
    for (department_id, group) in by_department {
        let mut batch: Vec<(Uuid, SyncBundle)> = Vec::new();
        let mut batch_bytes = 0usize;
        for (id, bundle, size) in group {
            if !batch.is_empty() && batch_bytes + size > SYNC_BATCH_BYTES {
                batches.push((department_id.clone(), std::mem::take(&mut batch)));
                batch_bytes = 0;
            }
            batch_bytes += size;
            batch.push((id, bundle));
        }
        if !batch.is_empty() {
            batches.push((department_id, batch));
        }
    }

    for (department_id, group) in batches {
        let item_ids: Vec<Uuid> = group.iter().map(|(id, _)| *id).collect();
        let bundles: Vec<SyncBundle> = group.into_iter().map(|(_, b)| b).collect();

        let batch = SyncBatch {
            source_host_id: state.host_id.clone(),
            source_user_id: state.default_user.clone(),
            department_id: department_id.clone(),
            bundles,
        };

        let mut req = sync_cfg.http_client.post(&endpoint).json(&batch);
        if let Some(api_key) = sync_cfg
            .api_key
            .as_deref()
            .map(str::trim)
            .filter(|k| !k.is_empty())
        {
            req = req.bearer_auth(api_key);
        }

        match req.send().await {
            Ok(resp) if resp.status().is_success() => {
                for id in item_ids {
                    state.store.mark_outbox_synced(id).await?;
                    report.synced += 1;
                }
                state.resolve_problem(ProblemKind::HubSync);
            }
            Ok(resp) => {
                let status = resp.status().as_u16();
                let body = resp.text().await.unwrap_or_default();
                let err_msg = format!(
                    "hub sync rejected batch with HTTP {status}: {}",
                    truncate_str(&body, 256)
                );
                tracing::warn!(
                    department_id = %department_id,
                    status,
                    count = item_ids.len(),
                    error = %err_msg,
                    "Hub sync batch delivery failed; keeping items queued"
                );
                state.report_problem(ProblemKind::HubSync, &hub_refusal(status));
                for id in item_ids {
                    record_outbox_failure(state, id, &err_msg).await;
                    report.failed += 1;
                }
            }
            Err(err) => {
                let err_msg = format!("hub sync request failed: {err}");
                state.report_problem(ProblemKind::HubSync, describe_hub_error(&err));
                tracing::warn!(
                    department_id = %department_id,
                    count = item_ids.len(),
                    error = %err_msg,
                    "Hub unreachable during sync; keeping items durably queued for retry"
                );
                for id in item_ids {
                    record_outbox_failure(state, id, &err_msg).await;
                    report.failed += 1;
                }
            }
        }
    }

    Ok(report)
}

/// The most one sync request holds. The hub refuses a request over 16 MiB.
const SYNC_BATCH_BYTES: usize = 12 * 1024 * 1024;

/// Makes a queued run fit to leave this computer, and returns its size in bytes.
///
/// A run queued by an earlier build can still hold images and other binary data, and can be
/// larger than a run may be now. Neither goes to a hub: binary data is replaced by a note and
/// an oversized run is shortened, exactly as a new run is when it is captured. A run that
/// needs neither is sent as it was queued.
fn prepare_for_hub(bundle: &mut SyncBundle, queued_bytes: usize) -> usize {
    let run = &mut bundle.analyzed.run;
    let binary = fm_redact::strip_binary_from_run(run);
    let shortened = fm_redact::shorten_run_to_fit(run, fm_core::RUN_SIZE_BUDGET_BYTES);
    if binary.replaced == 0 && shortened.is_none() {
        return queued_bytes;
    }
    bundle.analyzed.report.engineering.redaction_summary = run.redaction_summary.clone();
    serde_json::to_vec(bundle).map(|bytes| bytes.len()).unwrap_or(queued_bytes)
}

/// Notes a failed attempt on an outbox item. If even that cannot be written, the item still
/// stays queued, and the database problem is reported.
async fn record_outbox_failure(state: &AppState, id: Uuid, message: &str) {
    if let Err(err) = state.store.record_outbox_failure(id, message).await {
        tracing::warn!(outbox_id = %id, error = %err, "Failed to record a sync attempt");
        state.report_problem(ProblemKind::Database, &err.to_string());
    }
}

/// The problem detail for a batch the hub refused, in words a person can act on.
fn hub_refusal(status: u16) -> String {
    match status {
        401 => "the hub turned down this computer's sync key (HTTP 401)".to_string(),
        403 => "this computer's key may not send runs to the hub (HTTP 403)".to_string(),
        _ => format!("HTTP {status}"),
    }
}

/// Asks the hub once whether it takes this computer's sync key, so a wrong or revoked key is
/// reported when the companion starts, not only once the first run is waiting to be sent.
pub async fn check_sync_key(state: &AppState) {
    let Some(sync_cfg) = &state.sync_config else {
        return;
    };
    let check = crate::lifecycle::check_hub_key(&sync_cfg.hub_url, sync_cfg.api_key.as_deref()).await;
    let detail = match check {
        crate::lifecycle::HubKeyCheck::NoKey => {
            "the hub asks for a sync key and none is set on this computer".to_string()
        }
        crate::lifecycle::HubKeyCheck::Rejected { http_status } => hub_refusal(http_status),
        crate::lifecycle::HubKeyCheck::NoSyncPermission => hub_refusal(403),
        crate::lifecycle::HubKeyCheck::Accepted | crate::lifecycle::HubKeyCheck::Unknown { .. } => {
            return;
        }
    };
    tracing::warn!(detail = %detail, "The hub does not take this computer's sync key");
    state.report_problem(ProblemKind::HubSync, &detail);
}

fn describe_hub_error(err: &reqwest::Error) -> &'static str {
    if err.is_timeout() {
        "The hub did not answer in time"
    } else if err.is_connect() {
        "Could not connect to the hub"
    } else {
        "The request to the hub could not be sent"
    }
}

/// Brings back the "runs are not reaching the hub" problem after a restart. Failed attempts
/// are kept on each outbox item, so runs that were already failing before the restart are
/// reported again without waiting for the next attempt.
pub async fn restore_sync_problem(state: &AppState) {
    if state.sync_config.is_none() {
        return;
    }
    let pending = match state.store.list_pending_outbox(OUTBOX_BATCH_LIMIT).await {
        Ok(items) => items,
        Err(err) => {
            tracing::warn!(error = %err, "Failed to read the sync outbox at startup");
            state.report_problem(ProblemKind::Database, &err.to_string());
            return;
        }
    };
    let failing: Vec<_> = pending.iter().filter(|item| item.attempts > 0).collect();
    let Some(first_seen) = failing.iter().map(|item| item.created_at).min() else {
        return;
    };
    state.problems().report_since(
        ProblemKind::HubSync,
        &format!(
            "{} waiting from before the last restart",
            if failing.len() == 1 {
                "1 run was".to_string()
            } else {
                format!("{} runs were", failing.len())
            }
        ),
        failing.len() as u64,
        first_seen,
    );
}

/// Spawns the periodic background Local -> Hub sync loop when `state.sync_config` is configured.
pub fn spawn_sync_loop(state: AppState) -> Option<JoinHandle<()>> {
    let sync_cfg = state.sync_config.clone()?;
    let interval_secs = sync_cfg.interval_secs.max(1);

    let handle = tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_secs(interval_secs));
        ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);

        // Skip immediate startup tick so server finishes binding cleanly first.
        ticker.tick().await;
        restore_sync_problem(&state).await;
        check_sync_key(&state).await;

        loop {
            ticker.tick().await;
            match flush_outbox_once(&state).await {
                Ok(rep) if rep.attempted > 0 => {
                    tracing::info!(
                        attempted = rep.attempted,
                        synced = rep.synced,
                        failed = rep.failed,
                        "Completed periodic Local -> Hub sync pass"
                    );
                }
                Ok(_) => {}
                Err(err) => {
                    tracing::warn!(error = %err, "Periodic Local -> Hub sync loop encountered error");
                    state.report_problem(ProblemKind::Database, &err.to_string());
                }
            }
        }
    });

    Some(handle)
}

fn truncate_str(s: &str, max_chars: usize) -> String {
    let mut chars = s.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{head}...")
    } else {
        head
    }
}
