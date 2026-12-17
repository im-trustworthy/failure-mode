//! Takes binary data out of runs that are already stored.
//!
//! FailureMode keeps text only, and replaces an image or other binary payload by a note when
//! a run is captured. A run stored by a version from before that still holds what it was
//! sent. `failuremode strip-binary` goes through the stored runs and the runs queued for a
//! hub once, and replaces those payloads in the same way. Nothing else about a run changes:
//! not its verdict, its findings, its counts or its place in the list.

use fm_core::{AnalyzedRun, RunFilter, SyncBundle};
use fm_redact::BinaryStats;
use fm_store::{Store, StoreError};
use serde::Serialize;

const PAGE: u32 = 100;

/// What one pass found, and what it changed when it was allowed to.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct StripStoredReport {
    /// False for a pass that only looked.
    pub applied: bool,
    pub runs_read: u64,
    /// Stored runs that held binary data.
    pub runs_with_binary: u64,
    /// Runs queued for a hub, sent or not, that held binary data.
    pub queued_with_binary: u64,
    /// Payloads replaced by a note, or that would be.
    pub payloads: u64,
    /// Their size, in bytes.
    pub bytes: u64,
    /// Stored rows that could not be read. They are left as they are.
    pub unreadable: u64,
    /// Whether the database gave the disk space back. `None` when it was not asked to.
    pub compacted: Option<bool>,
}

impl StripStoredReport {
    fn add(&mut self, stats: BinaryStats) {
        self.payloads += u64::from(stats.replaced);
        self.bytes += stats.bytes;
    }

    /// The report in plain words, one sentence to a line.
    pub fn lines(&self) -> Vec<String> {
        let size = fm_core::plain_size(self.bytes);
        let count = |n: u64, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
        let payloads = count(self.payloads, "image or other binary payload", "images or other binary payloads");
        let holders = self.runs_with_binary + self.queued_with_binary;
        let mut lines = vec![format!("Read {}.", count(self.runs_read, "stored run", "stored runs"))];
        if self.payloads == 0 {
            lines.push("No image or other binary data was found. Nothing to do.".to_string());
        } else if self.applied {
            lines.push(format!(
                "Replaced {payloads} ({size}) with a note, in {} and {}.",
                count(self.runs_with_binary, "stored run", "stored runs"),
                count(self.queued_with_binary, "run queued for a hub", "runs queued for a hub")
            ));
            lines.push(match self.compacted {
                Some(true) => "The database file was compacted, so the old data is gone from the disk.".to_string(),
                _ => "The database file could not be compacted, so the old data may still be in the file. Stop FailureMode and run this command again.".to_string(),
            });
        } else {
            lines.push(format!(
                "Found {payloads} ({size}) in {}. Nothing was changed.",
                count(holders, "run", "runs")
            ));
            lines.push("To replace them with a note, run this again with --apply. That cannot be undone.".to_string());
        }
        if self.unreadable > 0 {
            lines.push(format!(
                "{} could not be read and left as found.",
                count(self.unreadable, "stored row", "stored rows")
            ));
        }
        lines
    }
}

/// Replaces every binary payload in a stored run and its report, and counts them on the run.
fn strip_analyzed(analyzed: &mut AnalyzedRun) -> Result<BinaryStats, serde_json::Error> {
    let mut stats = fm_redact::strip_binary_from_run(&mut analyzed.run);

    // The findings and the reports can quote a tool result, so they are gone through too.
    let mut whole = serde_json::to_value(&*analyzed)?;
    let rest = fm_redact::strip_binary(&mut whole);
    if rest.replaced > 0 {
        *analyzed = serde_json::from_value(whole)?;
        let summary = &mut analyzed.run.redaction_summary;
        summary.binary_not_stored = summary.binary_not_stored.saturating_add(rest.replaced);
        summary.binary_bytes_not_stored = summary.binary_bytes_not_stored.saturating_add(rest.bytes);
        stats.replaced += rest.replaced;
        stats.bytes += rest.bytes;
    }
    if stats.replaced > 0 {
        analyzed.report.engineering.redaction_summary = analyzed.run.redaction_summary.clone();
    }
    Ok(stats)
}

/// Goes through every stored run and every run queued for a hub. With `apply`, each one that
/// holds binary data is written back without it, the change is put in the audit log, and the
/// database is asked to give the disk space back. Without it, nothing is written.
pub async fn strip_stored_binary(store: &dyn Store, apply: bool) -> Result<StripStoredReport, StoreError> {
    let mut report = StripStoredReport { applied: apply, ..Default::default() };

    let mut offset = 0u32;
    loop {
        let filter = RunFilter { limit: Some(PAGE), offset: Some(offset), ..Default::default() };
        let page = store.list_runs(&filter).await?;
        if page.is_empty() {
            break;
        }
        offset += page.len() as u32;
        for summary in page {
            report.runs_read += 1;
            let mut analyzed = match store.get_analyzed_run(summary.run_id, None).await {
                Ok(Some(analyzed)) => analyzed,
                Ok(None) => continue,
                Err(_) => {
                    report.unreadable += 1;
                    continue;
                }
            };
            let Ok(stats) = strip_analyzed(&mut analyzed) else {
                report.unreadable += 1;
                continue;
            };
            if stats.replaced == 0 {
                continue;
            }
            report.runs_with_binary += 1;
            report.add(stats);
            if apply {
                store.rewrite_run_payload(&analyzed).await?;
            }
        }
    }

    let mut offset = 0u32;
    loop {
        let page = store.list_outbox_page(offset, PAGE).await?;
        if page.is_empty() {
            break;
        }
        offset += page.len() as u32;
        for item in page {
            let Ok(mut bundle) = serde_json::from_str::<SyncBundle>(&item.payload_json) else {
                report.unreadable += 1;
                continue;
            };
            let Ok(stats) = strip_analyzed(&mut bundle.analyzed) else {
                report.unreadable += 1;
                continue;
            };
            if stats.replaced == 0 {
                continue;
            }
            report.queued_with_binary += 1;
            report.add(stats);
            if apply {
                store.rewrite_outbox_payload(item.id, &serde_json::to_string(&bundle)?).await?;
            }
        }
    }

    if apply && report.payloads > 0 {
        store
            .append_audit_event(
                "failuremode strip-binary",
                None,
                "maintenance.binary_stripped",
                "store",
                "runs",
                serde_json::json!({
                    "runs": report.runs_with_binary,
                    "queued_runs": report.queued_with_binary,
                    "payloads": report.payloads,
                    "bytes": report.bytes,
                }),
            )
            .await?;
        report.compacted = Some(store.compact().await.is_ok());
    }
    Ok(report)
}
