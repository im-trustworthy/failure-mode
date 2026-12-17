//! Persistence, tenant-scoped queries, offline sync outbox, tamper-evident audit log,
//! and scoped API key storage for FailureMode (SQLite WAL & PostgreSQL/Supabase).
//!
//! Compile-time security boundary: all storage APIs accept only [`fm_core::AnalyzedRun`]
//! (wrapping [`fm_core::RedactedRun`]) and never accept unredacted runs.

mod crypto;
mod error;
mod files;
mod postgres;
mod sqlite;
mod traits;

use std::sync::Arc;

pub use crypto::{hash_api_key, GENESIS_AUDIT_HASH};
pub use error::StoreError;
pub use files::{create_private_dir_all, find_loose_permissions, secure_data_dir};
pub use postgres::PostgresStore;
pub use sqlite::SqliteStore;
pub use traits::{DailyRunCount, Store};

/// Auto-detects PostgreSQL / Supabase (`postgres://` or `postgresql://`) vs. SQLite
/// file/`:memory:` URLs and returns a unified [`Store`] handle.
pub async fn connect_store(database_url: &str) -> Result<Arc<dyn Store>, StoreError> {
    let trimmed = database_url.trim();
    if trimmed.starts_with("postgres://") || trimmed.starts_with("postgresql://") {
        let pg = PostgresStore::connect(trimmed).await?;
        Ok(Arc::new(pg))
    } else {
        let sq = SqliteStore::connect(trimmed).await?;
        Ok(Arc::new(sq))
    }
}

/// Puts the sample mark, which the store keeps in a column of its own, back on a run that
/// was just read. A run without the mark never keeps a report that claims to be a sample.
/// True when the contract stored is the one a save expects to replace: both missing, or the
/// same in every field.
pub(crate) fn same_contract(
    stored: Option<&fm_core::MissionContract>,
    expected: Option<&fm_core::MissionContract>,
) -> bool {
    match (stored, expected) {
        (None, None) => true,
        (Some(stored), Some(expected)) => {
            serde_json::to_value(stored).ok() == serde_json::to_value(expected).ok()
        }
        _ => false,
    }
}

pub(crate) fn settle_sample_mark(analyzed: &mut fm_core::AnalyzedRun, is_sample: bool) {
    analyzed.run.sample = is_sample;
    if !is_sample {
        for text in [
            &mut analyzed.report.operator.what_happened,
            &mut analyzed.report.engineering.evidence_summary,
        ] {
            if text.starts_with(fm_core::SAMPLE_RUN_LABEL) {
                *text = fm_core::without_sample_label(text).to_string();
            }
        }
    }
}
