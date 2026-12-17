use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, SecondsFormat, Utc};
use fm_core::{
    AgentFleetSummary, AnalyzedRun, ApiKeyRecord, AuditEvent, BaselineSample, DataClassification,
    DeploymentMode, EscalationRecord, FailureCode, FailureCodeCount, FeedbackKind, FleetSummary,
    IntegrationSettings,
    IssueRecordOutcome, IssueStatus, MissionContract, OutboxItem, PruneReport, RiskTier, RoleScope,
    RunCoverage, RunFeedback, RunFilter, RunIdentity, RunStatus, RunSummary, Severity,
    StorageStats,
    SuppressionRule, SyncBundle, TrackedIssue, TriageClassification, VerdictStatus,
};
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteRow};
use sqlx::{QueryBuilder, Row, Sqlite, SqlitePool};
use tokio::sync::Mutex;
use uuid::Uuid;

use crate::crypto::{compute_audit_hash, GENESIS_AUDIT_HASH};
use crate::error::StoreError;
use crate::files::{create_private_dir_all, make_database_private};
use crate::traits::{DailyRunCount, Store};

const MIGRATION_001: &str = include_str!("../migrations/001_init.sql");

/// SQLite-backed implementation of [`Store`].
#[derive(Clone, Debug)]
pub struct SqliteStore {
    pool: SqlitePool,
    audit_lock: Arc<Mutex<()>>,
}

impl SqliteStore {
    /// Connects to a SQLite database given a URL or filesystem path and runs idempotent migrations.
    ///
    /// Supported forms:
    /// - `"sqlite::memory:"` / `":memory:"` / `"sqlite://:memory:"`
    /// - `"sqlite://path/to/file.db"` (including `"sqlite:///abs/path.db"`)
    /// - `"sqlite:path/to/file.db"`
    /// - Plain filesystem paths such as `"/tmp/test.db"` or `"./data/fm.db"`
    pub async fn connect(database_url: &str) -> Result<Self, StoreError> {
        let trimmed = database_url.trim();
        if trimmed.is_empty() {
            return Err(StoreError::InvalidInput(
                "database_url must not be empty".to_string(),
            ));
        }

        if is_in_memory_url(trimmed) {
            return Self::in_memory().await;
        }

        let path_part = extract_sqlite_file_path(trimmed)?;
        let path = Path::new(path_part);
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                create_private_dir_all(parent)?;
            }
        }
        make_database_private(path)?;

        let options = SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .foreign_keys(true)
            // Runs deleted by retention or the size cap are overwritten, not left readable in
            // free pages of the file.
            .pragma("secure_delete", "ON")
            .busy_timeout(Duration::from_secs(5));

        let pool = SqlitePoolOptions::new()
            .max_connections(8)
            .connect_with(options)
            .await?;

        Self::init(pool).await
    }

    /// Creates an isolated in-memory SQLite store backed by a single persistent connection
    /// so schema and data remain intact across all queries.
    pub async fn in_memory() -> Result<Self, StoreError> {
        let options = SqliteConnectOptions::new()
            .in_memory(true)
            .foreign_keys(true)
            .busy_timeout(Duration::from_secs(5));

        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .min_connections(1)
            .idle_timeout(None)
            .max_lifetime(None)
            .connect_with(options)
            .await?;

        Self::init(pool).await
    }

    async fn init(pool: SqlitePool) -> Result<Self, StoreError> {
        sqlx::raw_sql(MIGRATION_001).execute(&pool).await?;

        // The sample mark. A database from before it existed gets the column with every
        // run unmarked: runs an earlier build stored under the sample agent's name are
        // ordinary runs from now on, because nothing in them proves who made them.
        let run_cols: Vec<String> = sqlx::query("PRAGMA table_info(runs)")
            .fetch_all(&pool)
            .await?
            .into_iter()
            .filter_map(|r| r.try_get::<String, _>("name").ok())
            .collect();
        if !run_cols.iter().any(|c| c == "is_sample") {
            sqlx::query("ALTER TABLE runs ADD COLUMN is_sample BOOLEAN NOT NULL DEFAULT 0")
                .execute(&pool)
                .await?;
            // No run is marked at this point, so no issue may go on saying it is about a
            // sample. (A run's own report loses those words when it is read.)
            let label = fm_core::SAMPLE_RUN_LABEL;
            sqlx::query(
                "UPDATE tracked_issues SET operator_summary = ltrim(substr(operator_summary, ?)) \
                 WHERE substr(operator_summary, 1, ?) = ?",
            )
            .bind(label.chars().count() as i64 + 1)
            .bind(label.chars().count() as i64)
            .bind(label)
            .execute(&pool)
            .await?;
        }

        // Forward-compatible migration for SQLite databases created before the issue lifecycle columns existed.
        let cols: Vec<String> = sqlx::query("PRAGMA table_info(tracked_issues)")
            .fetch_all(&pool)
            .await?
            .into_iter()
            .filter_map(|r| r.try_get::<String, _>("name").ok())
            .collect();
        if !cols.iter().any(|c| c == "status") {
            sqlx::query("ALTER TABLE tracked_issues ADD COLUMN status TEXT NOT NULL DEFAULT 'open'")
                .execute(&pool)
                .await?;
        }
        if !cols.iter().any(|c| c == "resolution_note") {
            sqlx::query("ALTER TABLE tracked_issues ADD COLUMN resolution_note TEXT")
                .execute(&pool)
                .await?;
        }
        if !cols.iter().any(|c| c == "resolved_at") {
            sqlx::query("ALTER TABLE tracked_issues ADD COLUMN resolved_at TEXT")
                .execute(&pool)
                .await?;
        }
        if !cols.iter().any(|c| c == "triage_classification") {
            sqlx::query("ALTER TABLE tracked_issues ADD COLUMN triage_classification TEXT")
                .execute(&pool)
                .await?;
        }
        if !cols.iter().any(|c| c == "triage_note") {
            sqlx::query("ALTER TABLE tracked_issues ADD COLUMN triage_note TEXT")
                .execute(&pool)
                .await?;
        }
        if !cols.iter().any(|c| c == "draft_pr_url") {
            sqlx::query("ALTER TABLE tracked_issues ADD COLUMN draft_pr_url TEXT")
                .execute(&pool)
                .await?;
        }

        Ok(Self {
            pool,
            audit_lock: Arc::new(Mutex::new(())),
        })
    }

    /// Exposes the underlying [`SqlitePool`] (useful for diagnostics and audit tamper tests).
    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }
}

fn is_in_memory_url(url: &str) -> bool {
    matches!(url, ":memory:" | "sqlite::memory:" | "sqlite://:memory:")
        || url.starts_with("sqlite::memory:?")
        || url.starts_with("sqlite://:memory:?")
}

fn extract_sqlite_file_path(url: &str) -> Result<&str, StoreError> {
    let raw = if let Some(rest) = url.strip_prefix("sqlite://") {
        rest
    } else if let Some(rest) = url.strip_prefix("sqlite:") {
        rest
    } else {
        url
    };

    let path_part = raw.split('?').next().unwrap_or(raw).trim();
    if path_part.is_empty() {
        return Err(StoreError::InvalidInput(format!(
            "missing sqlite file path in database_url: {url}"
        )));
    }
    Ok(path_part)
}

#[async_trait]
impl Store for SqliteStore {
    async fn save_analyzed_run(&self, analyzed: &AnalyzedRun) -> Result<(), StoreError> {
        self.insert_run_immutable(analyzed, false).await?;
        Ok(())
    }

    async fn save_synced_run(&self, analyzed: &AnalyzedRun) -> Result<bool, StoreError> {
        self.insert_run_immutable(analyzed, true).await
    }

    async fn get_analyzed_run(
        &self,
        run_id: Uuid,
        department_scope: Option<&str>,
    ) -> Result<Option<AnalyzedRun>, StoreError> {
        let id = run_id.to_string();
        let row = match department_scope {
            Some(dept) => {
                sqlx::query("SELECT analyzed_json, is_sample FROM runs WHERE id = ? AND department_id = ?")
                    .bind(&id)
                    .bind(dept)
                    .fetch_optional(&self.pool)
                    .await?
            }
            None => {
                sqlx::query("SELECT analyzed_json, is_sample FROM runs WHERE id = ?")
                    .bind(&id)
                    .fetch_optional(&self.pool)
                    .await?
            }
        };

        match row {
            Some(row) => {
                let json: String = row.try_get("analyzed_json")?;
                let mut analyzed: AnalyzedRun = serde_json::from_str(&json)?;
                crate::settle_sample_mark(&mut analyzed, row.try_get("is_sample")?);
                Ok(Some(analyzed))
            }
            None => Ok(None),
        }
    }

    async fn list_runs(&self, filter: &RunFilter) -> Result<Vec<RunSummary>, StoreError> {
        let limit = i64::from(filter.limit.unwrap_or(50).min(500));
        let offset = i64::from(filter.offset.unwrap_or(0));

        let mut qb = QueryBuilder::<Sqlite>::new(
            r#"
            SELECT
                r.id,
                r.department_id,
                r.user_id,
                r.host_id,
                r.agent_id,
                r.deployment_mode,
                r.agent_version,
                r.model,
                r.started_at,
                r.ended_at,
                r.duration_ms,
                r.run_status,
                r.verdict_status,
                r.badge,
                r.operator_what_happened,
                r.failure_codes_json,
                r.severity,
                r.confidence,
                r.output_item_count,
                r.secrets_scrubbed,
                r.has_critic,
                r.is_sample,
                json_extract(r.analyzed_json, '$.tier1.coverage') AS coverage_json,
                (SELECT COUNT(*) FROM run_feedback f WHERE f.run_id = r.id) AS feedback_count
            FROM runs r
            WHERE 1=1
            "#,
        );

        if let Some(dept) = &filter.department_id {
            qb.push(" AND r.department_id = ").push_bind(dept);
        }
        if let Some(user) = &filter.user_id {
            qb.push(" AND r.user_id = ").push_bind(user);
        }
        if let Some(agent) = &filter.agent_id {
            qb.push(" AND r.agent_id = ").push_bind(agent);
        }
        if let Some(host) = &filter.host_id {
            qb.push(" AND r.host_id = ").push_bind(host);
        }
        if let Some(mode) = filter.deployment_mode {
            qb.push(" AND r.deployment_mode = ")
                .push_bind(deployment_mode_to_str(mode));
        }
        if let Some(status) = filter.status {
            qb.push(" AND r.verdict_status = ")
                .push_bind(verdict_status_to_str(status));
        }

        qb.push(" ORDER BY r.started_at DESC, r.id DESC LIMIT ")
            .push_bind(limit)
            .push(" OFFSET ")
            .push_bind(offset);

        let rows = qb.build().fetch_all(&self.pool).await?;
        let mut results = Vec::with_capacity(rows.len());
        for row in rows {
            results.push(row_to_run_summary(&row)?);
        }
        Ok(results)
    }

    async fn count_runs(&self, filter: &RunFilter) -> Result<u64, StoreError> {
        let mut qb = QueryBuilder::<Sqlite>::new("SELECT COUNT(*) AS cnt FROM runs r WHERE 1=1");

        if let Some(dept) = &filter.department_id {
            qb.push(" AND r.department_id = ").push_bind(dept);
        }
        if let Some(user) = &filter.user_id {
            qb.push(" AND r.user_id = ").push_bind(user);
        }
        if let Some(agent) = &filter.agent_id {
            qb.push(" AND r.agent_id = ").push_bind(agent);
        }
        if let Some(host) = &filter.host_id {
            qb.push(" AND r.host_id = ").push_bind(host);
        }
        if let Some(mode) = filter.deployment_mode {
            qb.push(" AND r.deployment_mode = ")
                .push_bind(deployment_mode_to_str(mode));
        }
        if let Some(status) = filter.status {
            qb.push(" AND r.verdict_status = ")
                .push_bind(verdict_status_to_str(status));
        }

        let row = qb.build().fetch_one(&self.pool).await?;
        let cnt: i64 = row.try_get("cnt")?;
        Ok(cnt.max(0) as u64)
    }

    async fn get_baseline_samples(
        &self,
        department_id: &str,
        agent_id: &str,
        limit: u32,
    ) -> Result<Vec<BaselineSample>, StoreError> {
        let rows = sqlx::query(
            r#"
            SELECT output_item_count, tool_call_count, duration_ms, token_count
            FROM runs
            WHERE department_id = ?
              AND agent_id = ?
              AND verdict_status != 'silent_failure'
              AND is_sample = 0
            ORDER BY started_at DESC, id DESC
            LIMIT ?
            "#,
        )
        .bind(department_id)
        .bind(agent_id)
        .bind(i64::from(limit))
        .fetch_all(&self.pool)
        .await?;

        let mut samples = Vec::with_capacity(rows.len());
        for row in rows {
            let output_item_count: Option<i64> = row.try_get("output_item_count")?;
            let tool_call_count: i64 = row.try_get("tool_call_count")?;
            let duration_ms: i64 = row.try_get("duration_ms")?;
            let token_count: Option<i64> = row.try_get("token_count")?;

            samples.push(BaselineSample {
                output_item_count: output_item_count.map(i64_to_u64).transpose()?,
                tool_call_count: i64_to_u64(tool_call_count)?,
                duration_ms,
                token_count: token_count.map(i64_to_u64).transpose()?,
            });
        }

        Ok(samples)
    }

    async fn save_contract(&self, contract: &MissionContract) -> Result<(), StoreError> {
        let contract_json = serde_json::to_string(contract)?;
        let now = format_ts(Utc::now());

        sqlx::query(
            r#"
            INSERT INTO mission_contracts (
                department_id, agent_id, mission, risk_tier,
                data_classification, contract_json, created_at, updated_at
            )
            VALUES (?, ?, ?, ?, ?, ?, ?, ?)
            ON CONFLICT(department_id, agent_id) DO UPDATE SET
                mission = excluded.mission,
                risk_tier = excluded.risk_tier,
                data_classification = excluded.data_classification,
                contract_json = excluded.contract_json,
                updated_at = excluded.updated_at
            "#,
        )
        .bind(&contract.department)
        .bind(&contract.agent_id)
        .bind(&contract.mission)
        .bind(risk_tier_to_str(contract.risk_tier))
        .bind(data_classification_to_str(contract.data_classification))
        .bind(&contract_json)
        .bind(&now)
        .bind(&now)
        .execute(&self.pool)
        .await?;

        Ok(())
    }

    async fn save_contract_if_unchanged(
        &self,
        contract: &MissionContract,
        expected: Option<&MissionContract>,
    ) -> Result<bool, StoreError> {
        let contract_json = serde_json::to_string(contract)?;
        let now = format_ts(Utc::now());

        // The write lock is taken before the stored contract is read, so no other
        // connection, in this process or another, can write between the read and the write.
        let mut tx = self.begin_write().await?;
        let stored: Option<String> = sqlx::query_scalar(
            "SELECT contract_json FROM mission_contracts WHERE department_id = ? AND agent_id = ?",
        )
        .bind(&contract.department)
        .bind(&contract.agent_id)
        .fetch_optional(&mut *tx)
        .await?;
        let stored: Option<MissionContract> = match stored {
            Some(json) => Some(serde_json::from_str(&json)?),
            None => None,
        };
        if !crate::same_contract(stored.as_ref(), expected) {
            return Ok(false);
        }

        sqlx::query(
            r#"
            INSERT INTO mission_contracts (
                department_id, agent_id, mission, risk_tier,
                data_classification, contract_json, created_at, updated_at
            )
            VALUES (?, ?, ?, ?, ?, ?, ?, ?)
            ON CONFLICT(department_id, agent_id) DO UPDATE SET
                mission = excluded.mission,
                risk_tier = excluded.risk_tier,
                data_classification = excluded.data_classification,
                contract_json = excluded.contract_json,
                updated_at = excluded.updated_at
            "#,
        )
        .bind(&contract.department)
        .bind(&contract.agent_id)
        .bind(&contract.mission)
        .bind(risk_tier_to_str(contract.risk_tier))
        .bind(data_classification_to_str(contract.data_classification))
        .bind(&contract_json)
        .bind(&now)
        .bind(&now)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(true)
    }

    async fn get_contract(
        &self,
        department_id: &str,
        agent_id: &str,
    ) -> Result<Option<MissionContract>, StoreError> {
        let row = sqlx::query(
            "SELECT contract_json FROM mission_contracts WHERE department_id = ? AND agent_id = ?",
        )
        .bind(department_id)
        .bind(agent_id)
        .fetch_optional(&self.pool)
        .await?;

        match row {
            Some(row) => {
                let json: String = row.try_get("contract_json")?;
                let contract: MissionContract = serde_json::from_str(&json)?;
                Ok(Some(contract))
            }
            None => Ok(None),
        }
    }

    async fn delete_contract(
        &self,
        department_id: &str,
        agent_id: &str,
    ) -> Result<Option<MissionContract>, StoreError> {
        let removed: Option<String> = sqlx::query_scalar(
            "DELETE FROM mission_contracts WHERE department_id = ? AND agent_id = ? RETURNING contract_json",
        )
        .bind(department_id)
        .bind(agent_id)
        .fetch_optional(&self.pool)
        .await?;

        match removed {
            Some(json) => Ok(Some(serde_json::from_str(&json)?)),
            None => Ok(None),
        }
    }

    async fn list_contracts(
        &self,
        department_scope: Option<&str>,
    ) -> Result<Vec<MissionContract>, StoreError> {
        let rows = match department_scope {
            Some(dept) => {
                sqlx::query(
                    r#"
                    SELECT contract_json
                    FROM mission_contracts
                    WHERE department_id = ?
                    ORDER BY department_id ASC, agent_id ASC
                    "#,
                )
                .bind(dept)
                .fetch_all(&self.pool)
                .await?
            }
            None => {
                sqlx::query(
                    r#"
                    SELECT contract_json
                    FROM mission_contracts
                    ORDER BY department_id ASC, agent_id ASC
                    "#,
                )
                .fetch_all(&self.pool)
                .await?
            }
        };

        let mut contracts = Vec::with_capacity(rows.len());
        for row in rows {
            let json: String = row.try_get("contract_json")?;
            contracts.push(serde_json::from_str(&json)?);
        }
        Ok(contracts)
    }

    async fn add_feedback(
        &self,
        feedback: &RunFeedback,
        department_scope: Option<&str>,
    ) -> Result<(), StoreError> {
        let run_id_str = feedback.run_id.to_string();
        let mut tx = self.begin_write().await?;

        let exists = match department_scope {
            Some(dept) => {
                sqlx::query("SELECT 1 FROM runs WHERE id = ? AND department_id = ?")
                    .bind(&run_id_str)
                    .bind(dept)
                    .fetch_optional(&mut *tx)
                    .await?
                    .is_some()
            }
            None => sqlx::query("SELECT 1 FROM runs WHERE id = ?")
                .bind(&run_id_str)
                .fetch_optional(&mut *tx)
                .await?
                .is_some(),
        };

        if !exists {
            return Err(StoreError::NotFound(format!(
                "run {} not found",
                feedback.run_id
            )));
        }

        let fb_id = Uuid::new_v4().to_string();
        let created_at = format_ts(feedback.created_at);

        sqlx::query(
            r#"
            INSERT INTO run_feedback (id, run_id, kind, note, actor, created_at)
            VALUES (?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind(&fb_id)
        .bind(&run_id_str)
        .bind(feedback_kind_to_str(&feedback.kind))
        .bind(&feedback.note)
        .bind(&feedback.actor)
        .bind(&created_at)
        .execute(&mut *tx)
        .await?;

        tx.commit().await?;
        Ok(())
    }

    async fn list_feedback(
        &self,
        run_id: Uuid,
        department_scope: Option<&str>,
    ) -> Result<Vec<RunFeedback>, StoreError> {
        let run_id_str = run_id.to_string();
        let rows = match department_scope {
            Some(dept) => {
                sqlx::query(
                    r#"
                    SELECT f.run_id, f.kind, f.note, f.actor, f.created_at
                    FROM run_feedback f
                    INNER JOIN runs r ON r.id = f.run_id
                    WHERE f.run_id = ? AND r.department_id = ?
                    ORDER BY f.created_at ASC, f.id ASC
                    "#,
                )
                .bind(&run_id_str)
                .bind(dept)
                .fetch_all(&self.pool)
                .await?
            }
            None => {
                sqlx::query(
                    r#"
                    SELECT f.run_id, f.kind, f.note, f.actor, f.created_at
                    FROM run_feedback f
                    WHERE f.run_id = ?
                    ORDER BY f.created_at ASC, f.id ASC
                    "#,
                )
                .bind(&run_id_str)
                .fetch_all(&self.pool)
                .await?
            }
        };

        let mut items = Vec::with_capacity(rows.len());
        for row in rows {
            let rid: String = row.try_get("run_id")?;
            let kind_str: String = row.try_get("kind")?;
            let note: Option<String> = row.try_get("note")?;
            let actor: String = row.try_get("actor")?;
            let created_at_str: String = row.try_get("created_at")?;

            items.push(RunFeedback {
                run_id: parse_uuid(&rid)?,
                kind: feedback_kind_from_str(&kind_str)?,
                note,
                actor,
                created_at: parse_ts(&created_at_str)?,
            });
        }
        Ok(items)
    }

    async fn list_escalations(
        &self,
        department_scope: Option<&str>,
        limit: u32,
    ) -> Result<Vec<EscalationRecord>, StoreError> {
        let limit = i64::from(limit.clamp(1, 1000));
        let rows = match department_scope {
            Some(dept) => {
                sqlx::query(
                    r#"
                    SELECT f.run_id, f.note, f.actor, f.created_at,
                           r.department_id, r.agent_id, r.user_id, r.verdict_status
                    FROM run_feedback f
                    INNER JOIN runs r ON r.id = f.run_id
                    WHERE f.kind = 'escalate_to_engineering' AND r.department_id = ?
                    ORDER BY f.created_at DESC, f.id DESC
                    LIMIT ?
                    "#,
                )
                .bind(dept)
                .bind(limit)
                .fetch_all(&self.pool)
                .await?
            }
            None => {
                sqlx::query(
                    r#"
                    SELECT f.run_id, f.note, f.actor, f.created_at,
                           r.department_id, r.agent_id, r.user_id, r.verdict_status
                    FROM run_feedback f
                    INNER JOIN runs r ON r.id = f.run_id
                    WHERE f.kind = 'escalate_to_engineering'
                    ORDER BY f.created_at DESC, f.id DESC
                    LIMIT ?
                    "#,
                )
                .bind(limit)
                .fetch_all(&self.pool)
                .await?
            }
        };

        let mut items = Vec::with_capacity(rows.len());
        for row in rows {
            let rid: String = row.try_get("run_id")?;
            let created_at_str: String = row.try_get("created_at")?;
            let verdict_str: String = row.try_get("verdict_status")?;

            items.push(EscalationRecord {
                run_id: parse_uuid(&rid)?,
                note: row.try_get("note")?,
                actor: row.try_get("actor")?,
                created_at: parse_ts(&created_at_str)?,
                department_id: row.try_get("department_id")?,
                agent_id: row.try_get("agent_id")?,
                user_id: row.try_get("user_id")?,
                verdict_status: verdict_status_from_str(&verdict_str)?,
            });
        }
        Ok(items)
    }

    async fn daily_run_counts(
        &self,
        since: DateTime<Utc>,
        department_scope: Option<&str>,
    ) -> Result<Vec<DailyRunCount>, StoreError> {
        // `started_at` is stored as RFC 3339 in UTC, so its first ten characters are the
        // UTC date and comparing the text compares the time.
        let mut qb = QueryBuilder::<Sqlite>::new(
            "SELECT substr(started_at, 1, 10) AS day, department_id, agent_id, is_sample, \
             COUNT(*) AS runs, \
             SUM(CASE WHEN verdict_status <> 'healthy' THEN 1 ELSE 0 END) AS flagged, \
             SUM(CASE WHEN verdict_status = 'healthy' \
                 AND json_extract(analyzed_json, '$.tier1.coverage.inspected') = 0 \
                 THEN 1 ELSE 0 END) AS nothing_to_check \
             FROM runs WHERE started_at >= ",
        );
        qb.push_bind(format_ts(since));
        if let Some(dept) = department_scope {
            qb.push(" AND department_id = ").push_bind(dept.to_string());
        }
        qb.push(" GROUP BY day, department_id, agent_id, is_sample ORDER BY day, department_id, agent_id, is_sample");

        let rows = qb.build().fetch_all(&self.pool).await?;
        let mut counts = Vec::with_capacity(rows.len());
        for row in rows {
            let runs: i64 = row.try_get("runs")?;
            let flagged: i64 = row.try_get("flagged")?;
            let nothing_to_check: i64 = row.try_get("nothing_to_check")?;
            counts.push(DailyRunCount {
                day: row.try_get("day")?,
                department_id: row.try_get("department_id")?,
                agent_id: row.try_get("agent_id")?,
                sample: row.try_get("is_sample")?,
                runs: runs.max(0) as u64,
                flagged: flagged.max(0) as u64,
                nothing_to_check: nothing_to_check.max(0) as u64,
            });
        }
        Ok(counts)
    }

    async fn get_fleet_summary(
        &self,
        department_scope: Option<&str>,
    ) -> Result<FleetSummary, StoreError> {
        let rows = match department_scope {
            Some(dept) => {
                sqlx::query(
                    r#"
                    SELECT
                        department_id,
                        agent_id,
                        is_sample,
                        host_id,
                        deployment_mode,
                        verdict_status,
                        failure_codes_json,
                        output_item_count,
                        secrets_scrubbed,
                        started_at,
                        ended_at,
                        CASE WHEN verdict_status = 'healthy'
                            THEN json_extract(analyzed_json, '$.tier1.coverage.inspected')
                        END AS coverage_inspected
                    FROM runs
                    WHERE department_id = ?
                    "#,
                )
                .bind(dept)
                .fetch_all(&self.pool)
                .await?
            }
            None => {
                sqlx::query(
                    r#"
                    SELECT
                        department_id,
                        agent_id,
                        is_sample,
                        host_id,
                        deployment_mode,
                        verdict_status,
                        failure_codes_json,
                        output_item_count,
                        secrets_scrubbed,
                        started_at,
                        ended_at,
                        CASE WHEN verdict_status = 'healthy'
                            THEN json_extract(analyzed_json, '$.tier1.coverage.inspected')
                        END AS coverage_inspected
                    FROM runs
                    "#,
                )
                .fetch_all(&self.pool)
                .await?
            }
        };

        let mut total_runs: u64 = 0;
        let mut healthy_runs: u64 = 0;
        let mut nothing_to_check_runs: u64 = 0;
        let mut caveat_runs: u64 = 0;
        let mut silent_failure_runs: u64 = 0;
        let mut total_secrets_scrubbed: u64 = 0;
        let mut local_runs: u64 = 0;
        let mut cloud_runs: u64 = 0;
        let mut hub_synced_runs: u64 = 0;

        let mut unique_hosts: HashSet<String> = HashSet::new();
        let mut failure_code_counts: HashMap<FailureCode, u64> = HashMap::new();
        let mut agents_acc: BTreeMap<(String, String, bool), AgentAccumulator> = BTreeMap::new();

        for row in rows {
            let department_id: String = row.try_get("department_id")?;
            let agent_id: String = row.try_get("agent_id")?;
            let is_sample: bool = row.try_get("is_sample")?;
            let host_id: String = row.try_get("host_id")?;
            let mode_str: String = row.try_get("deployment_mode")?;
            let verdict_str: String = row.try_get("verdict_status")?;
            let failure_codes_json: String = row.try_get("failure_codes_json")?;
            let output_item_count: Option<i64> = row.try_get("output_item_count")?;
            let secrets_scrubbed_i64: i64 = row.try_get("secrets_scrubbed")?;
            let started_at_str: String = row.try_get("started_at")?;
            let ended_at_str: String = row.try_get("ended_at")?;
            // Only read for clean runs. Null on a run recorded before coverage was counted.
            let coverage_inspected: Option<i64> = row.try_get("coverage_inspected")?;

            let mode = deployment_mode_from_str(&mode_str)?;
            let verdict = verdict_status_from_str(&verdict_str)?;
            let nothing_to_check =
                verdict == VerdictStatus::Healthy && coverage_inspected == Some(0);
            let failure_codes: Vec<FailureCode> = serde_json::from_str(&failure_codes_json)?;
            let output_count = output_item_count.map(i64_to_u64).transpose()?;
            let secrets = i64_to_u64(secrets_scrubbed_i64)?;
            let started_at = parse_ts(&started_at_str)?;
            let ended_at = parse_ts(&ended_at_str)?;
            let seen_at = ended_at.max(started_at);

            total_runs += 1;
            total_secrets_scrubbed = total_secrets_scrubbed.saturating_add(secrets);
            unique_hosts.insert(host_id.clone());

            match verdict {
                VerdictStatus::Healthy => healthy_runs += 1,
                VerdictStatus::Caveat => caveat_runs += 1,
                VerdictStatus::SilentFailure => silent_failure_runs += 1,
            }
            if nothing_to_check {
                nothing_to_check_runs += 1;
            }

            match mode {
                DeploymentMode::Local => local_runs += 1,
                DeploymentMode::Cloud => cloud_runs += 1,
                DeploymentMode::HubSynced => hub_synced_runs += 1,
            }

            for code in failure_codes {
                *failure_code_counts.entry(code).or_insert(0) += 1;
            }

            let entry = agents_acc
                .entry((department_id, agent_id, is_sample))
                .or_insert_with(|| AgentAccumulator::new(seen_at));
            entry.record(mode, host_id, verdict, secrets, output_count, seen_at);
            if nothing_to_check {
                entry.nothing_to_check_runs += 1;
            }
        }

        let mut top_failure_codes: Vec<FailureCodeCount> = failure_code_counts
            .into_iter()
            .map(|(code, count)| FailureCodeCount { code, count })
            .collect();
        top_failure_codes.sort_by(|a, b| {
            b.count
                .cmp(&a.count)
                .then_with(|| a.code.as_str().cmp(b.code.as_str()))
        });

        let agents: Vec<AgentFleetSummary> = agents_acc
            .into_iter()
            .map(|((department_id, agent_id, sample), acc)| {
                let mut summary = acc.into_summary(department_id, agent_id);
                summary.sample = sample;
                summary
            })
            .collect();

        Ok(FleetSummary {
            total_runs,
            healthy_runs,
            verified_runs: healthy_runs - nothing_to_check_runs,
            nothing_to_check_runs,
            caveat_runs,
            silent_failure_runs,
            total_secrets_scrubbed,
            unique_agents: agents.len() as u64,
            unique_hosts: unique_hosts.len() as u64,
            local_runs,
            cloud_runs,
            hub_synced_runs,
            top_failure_codes,
            agents,
        })
    }

    async fn enqueue_sync_bundle(&self, bundle: &SyncBundle) -> Result<OutboxItem, StoreError> {
        let id = Uuid::new_v4();
        let run_id = bundle.analyzed.run.id;
        let payload_json = serde_json::to_string(bundle)?;
        let created_at = Utc::now();

        sqlx::query(
            r#"
            INSERT INTO sync_outbox (
                id, run_id, payload_json, attempts, last_error, created_at, synced_at
            )
            VALUES (?, ?, ?, 0, NULL, ?, NULL)
            "#,
        )
        .bind(id.to_string())
        .bind(run_id.to_string())
        .bind(&payload_json)
        .bind(format_ts(created_at))
        .execute(&self.pool)
        .await?;

        Ok(OutboxItem {
            id,
            run_id,
            payload_json,
            attempts: 0,
            last_error: None,
            created_at,
            synced_at: None,
        })
    }

    async fn list_pending_outbox(&self, limit: u32) -> Result<Vec<OutboxItem>, StoreError> {
        let rows = sqlx::query(
            r#"
            SELECT id, run_id, payload_json, attempts, last_error, created_at, synced_at
            FROM sync_outbox
            WHERE synced_at IS NULL
            ORDER BY created_at ASC, id ASC
            LIMIT ?
            "#,
        )
        .bind(i64::from(limit))
        .fetch_all(&self.pool)
        .await?;

        let mut items = Vec::with_capacity(rows.len());
        for row in rows {
            items.push(row_to_outbox_item(&row)?);
        }
        Ok(items)
    }

    async fn rewrite_run_payload(&self, analyzed: &AnalyzedRun) -> Result<bool, StoreError> {
        let analyzed_json = serde_json::to_string(analyzed)?;
        let res = sqlx::query("UPDATE runs SET analyzed_json = ? WHERE id = ?")
            .bind(&analyzed_json)
            .bind(analyzed.run.id.to_string())
            .execute(&self.pool)
            .await?;
        Ok(res.rows_affected() > 0)
    }

    async fn list_outbox_page(&self, offset: u32, limit: u32) -> Result<Vec<OutboxItem>, StoreError> {
        let rows = sqlx::query(
            r#"
            SELECT id, run_id, payload_json, attempts, last_error, created_at, synced_at
            FROM sync_outbox
            ORDER BY created_at ASC, id ASC
            LIMIT ? OFFSET ?
            "#,
        )
        .bind(i64::from(limit))
        .bind(i64::from(offset))
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(row_to_outbox_item).collect()
    }

    async fn rewrite_outbox_payload(&self, id: Uuid, payload_json: &str) -> Result<bool, StoreError> {
        let res = sqlx::query("UPDATE sync_outbox SET payload_json = ? WHERE id = ?")
            .bind(payload_json)
            .bind(id.to_string())
            .execute(&self.pool)
            .await?;
        Ok(res.rows_affected() > 0)
    }

    async fn compact(&self) -> Result<(), StoreError> {
        sqlx::query("VACUUM").execute(&self.pool).await?;
        sqlx::query("PRAGMA wal_checkpoint(TRUNCATE)").execute(&self.pool).await?;
        Ok(())
    }

    async fn mark_outbox_synced(&self, id: Uuid) -> Result<(), StoreError> {
        let now = format_ts(Utc::now());
        let res = sqlx::query("UPDATE sync_outbox SET synced_at = ? WHERE id = ?")
            .bind(&now)
            .bind(id.to_string())
            .execute(&self.pool)
            .await?;

        if res.rows_affected() == 0 {
            return Err(StoreError::NotFound(format!("outbox item {id} not found")));
        }
        Ok(())
    }

    async fn record_outbox_failure(&self, id: Uuid, err: &str) -> Result<(), StoreError> {
        let res = sqlx::query(
            "UPDATE sync_outbox SET attempts = attempts + 1, last_error = ? WHERE id = ?",
        )
        .bind(err)
        .bind(id.to_string())
        .execute(&self.pool)
        .await?;

        if res.rows_affected() == 0 {
            return Err(StoreError::NotFound(format!("outbox item {id} not found")));
        }
        Ok(())
    }

    async fn append_audit_event(
        &self,
        actor: &str,
        department_id: Option<&str>,
        action: &str,
        resource_type: &str,
        resource_id: &str,
        details: serde_json::Value,
    ) -> Result<AuditEvent, StoreError> {
        let _guard = self.audit_lock.lock().await;
        let mut tx = self.begin_write().await?;

        let prev_row =
            sqlx::query("SELECT hash FROM audit_events ORDER BY seq DESC LIMIT 1")
                .fetch_optional(&mut *tx)
                .await?;

        let prev_hash = match prev_row {
            Some(row) => row.try_get::<String, _>("hash")?,
            None => GENESIS_AUDIT_HASH.to_string(),
        };

        let id = Uuid::new_v4();
        let id_str = id.to_string();
        let timestamp = Utc::now();
        let timestamp_str = format_ts(timestamp);
        let details_json = serde_json::to_string(&details)?;

        let hash = compute_audit_hash(
            &prev_hash,
            &id_str,
            &timestamp_str,
            actor,
            department_id,
            action,
            resource_type,
            resource_id,
            &details_json,
        );

        let inserted = sqlx::query(
            r#"
            INSERT INTO audit_events (
                id, timestamp, actor, department_id, action,
                resource_type, resource_id, details_json, prev_hash, hash
            )
            VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            RETURNING seq
            "#,
        )
        .bind(&id_str)
        .bind(&timestamp_str)
        .bind(actor)
        .bind(department_id)
        .bind(action)
        .bind(resource_type)
        .bind(resource_id)
        .bind(&details_json)
        .bind(&prev_hash)
        .bind(&hash)
        .fetch_one(&mut *tx)
        .await?;

        let seq: i64 = inserted.try_get("seq")?;
        tx.commit().await?;

        Ok(AuditEvent {
            id,
            seq,
            timestamp,
            actor: actor.to_string(),
            department_id: department_id.map(str::to_string),
            action: action.to_string(),
            resource_type: resource_type.to_string(),
            resource_id: resource_id.to_string(),
            details,
            prev_hash,
            hash,
        })
    }

    async fn list_audit_events(
        &self,
        department_scope: Option<&str>,
        limit: u32,
    ) -> Result<Vec<AuditEvent>, StoreError> {
        let rows = match department_scope {
            Some(dept) => {
                sqlx::query(
                    r#"
                    SELECT
                        seq, id, timestamp, actor, department_id, action,
                        resource_type, resource_id, details_json, prev_hash, hash
                    FROM audit_events
                    WHERE department_id = ?
                    ORDER BY seq DESC
                    LIMIT ?
                    "#,
                )
                .bind(dept)
                .bind(i64::from(limit))
                .fetch_all(&self.pool)
                .await?
            }
            None => {
                sqlx::query(
                    r#"
                    SELECT
                        seq, id, timestamp, actor, department_id, action,
                        resource_type, resource_id, details_json, prev_hash, hash
                    FROM audit_events
                    ORDER BY seq DESC
                    LIMIT ?
                    "#,
                )
                .bind(i64::from(limit))
                .fetch_all(&self.pool)
                .await?
            }
        };

        let mut events = Vec::with_capacity(rows.len());
        for row in rows {
            events.push(row_to_audit_event(&row)?);
        }
        Ok(events)
    }

    async fn list_audit_events_by_action(
        &self,
        action: &str,
        department_scope: Option<&str>,
        limit: u32,
    ) -> Result<Vec<AuditEvent>, StoreError> {
        let rows = match department_scope {
            Some(dept) => {
                sqlx::query(
                    r#"
                    SELECT
                        seq, id, timestamp, actor, department_id, action,
                        resource_type, resource_id, details_json, prev_hash, hash
                    FROM audit_events
                    WHERE action = ? AND department_id = ?
                    ORDER BY seq DESC
                    LIMIT ?
                    "#,
                )
                .bind(action)
                .bind(dept)
                .bind(i64::from(limit))
                .fetch_all(&self.pool)
                .await?
            }
            None => {
                sqlx::query(
                    r#"
                    SELECT
                        seq, id, timestamp, actor, department_id, action,
                        resource_type, resource_id, details_json, prev_hash, hash
                    FROM audit_events
                    WHERE action = ?
                    ORDER BY seq DESC
                    LIMIT ?
                    "#,
                )
                .bind(action)
                .bind(i64::from(limit))
                .fetch_all(&self.pool)
                .await?
            }
        };

        let mut events = Vec::with_capacity(rows.len());
        for row in rows {
            events.push(row_to_audit_event(&row)?);
        }
        Ok(events)
    }

    async fn verify_audit_chain(&self) -> Result<bool, StoreError> {
        let rows = sqlx::query(
            r#"
            SELECT
                seq, id, timestamp, actor, department_id, action,
                resource_type, resource_id, details_json, prev_hash, hash
            FROM audit_events
            ORDER BY seq ASC
            "#,
        )
        .fetch_all(&self.pool)
        .await?;

        let mut expected_prev_hash = GENESIS_AUDIT_HASH.to_string();

        for (expected_seq, row) in (1_i64..).zip(rows) {
            let seq: i64 = row.try_get("seq")?;
            let id: String = row.try_get("id")?;
            let timestamp: String = row.try_get("timestamp")?;
            let actor: String = row.try_get("actor")?;
            let department_id: Option<String> = row.try_get("department_id")?;
            let action: String = row.try_get("action")?;
            let resource_type: String = row.try_get("resource_type")?;
            let resource_id: String = row.try_get("resource_id")?;
            let details_json: String = row.try_get("details_json")?;
            let prev_hash: String = row.try_get("prev_hash")?;
            let hash: String = row.try_get("hash")?;

            if seq != expected_seq {
                return Err(StoreError::AuditIntegrity(format!(
                    "audit sequence gap detected: expected seq {expected_seq}, found {seq}"
                )));
            }

            if prev_hash != expected_prev_hash {
                return Err(StoreError::AuditIntegrity(format!(
                    "audit chain broken at seq {seq}: expected prev_hash {expected_prev_hash}, found {prev_hash}"
                )));
            }

            Uuid::parse_str(&id).map_err(|e| {
                StoreError::AuditIntegrity(format!("invalid event id at seq {seq}: {e}"))
            })?;
            DateTime::parse_from_rfc3339(&timestamp).map_err(|e| {
                StoreError::AuditIntegrity(format!("invalid timestamp at seq {seq}: {e}"))
            })?;
            serde_json::from_str::<serde_json::Value>(&details_json).map_err(|e| {
                StoreError::AuditIntegrity(format!("invalid details_json at seq {seq}: {e}"))
            })?;

            let recomputed = compute_audit_hash(
                &prev_hash,
                &id,
                &timestamp,
                &actor,
                department_id.as_deref(),
                &action,
                &resource_type,
                &resource_id,
                &details_json,
            );

            if recomputed != hash {
                return Err(StoreError::AuditIntegrity(format!(
                    "audit hash mismatch at seq {seq} (event {id}): expected {recomputed}, found {hash}"
                )));
            }

            expected_prev_hash = hash;
        }

        Ok(true)
    }

    async fn create_api_key(&self, record: &ApiKeyRecord) -> Result<(), StoreError> {
        let scopes_json = serde_json::to_string(&record.scopes)?;
        let created_at = format_ts(record.created_at);
        let revoked_at = record.revoked_at.map(format_ts);

        sqlx::query(
            r#"
            INSERT INTO api_keys (
                id, name, key_hash, department_id, scopes_json, created_at, revoked_at
            )
            VALUES (?, ?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind(record.id.to_string())
        .bind(&record.name)
        .bind(&record.key_hash)
        .bind(&record.department_id)
        .bind(&scopes_json)
        .bind(&created_at)
        .bind(revoked_at)
        .execute(&self.pool)
        .await?;

        Ok(())
    }

    async fn find_api_key_by_hash(
        &self,
        key_hash: &str,
    ) -> Result<Option<ApiKeyRecord>, StoreError> {
        let row = sqlx::query(
            r#"
            SELECT id, name, key_hash, department_id, scopes_json, created_at, revoked_at
            FROM api_keys
            WHERE key_hash = ? AND revoked_at IS NULL
            "#,
        )
        .bind(key_hash)
        .fetch_optional(&self.pool)
        .await?;

        match row {
            Some(row) => Ok(Some(row_to_api_key_record(&row)?)),
            None => Ok(None),
        }
    }

    async fn list_api_keys(
        &self,
        department_scope: Option<&str>,
    ) -> Result<Vec<ApiKeyRecord>, StoreError> {
        let rows = match department_scope {
            Some(dept) => {
                sqlx::query(
                    r#"
                    SELECT id, name, key_hash, department_id, scopes_json, created_at, revoked_at
                    FROM api_keys
                    WHERE department_id = ?
                    ORDER BY created_at DESC, id ASC
                    "#,
                )
                .bind(dept)
                .fetch_all(&self.pool)
                .await?
            }
            None => {
                sqlx::query(
                    r#"
                    SELECT id, name, key_hash, department_id, scopes_json, created_at, revoked_at
                    FROM api_keys
                    ORDER BY created_at DESC, id ASC
                    "#,
                )
                .fetch_all(&self.pool)
                .await?
            }
        };

        let mut records = Vec::with_capacity(rows.len());
        for row in rows {
            records.push(row_to_api_key_record(&row)?);
        }
        Ok(records)
    }

    async fn revoke_api_key(&self, id: Uuid) -> Result<(), StoreError> {
        let now = format_ts(Utc::now());
        let res = sqlx::query(
            "UPDATE api_keys SET revoked_at = COALESCE(revoked_at, ?) WHERE id = ?",
        )
        .bind(&now)
        .bind(id.to_string())
        .execute(&self.pool)
        .await?;

        if res.rows_affected() == 0 {
            return Err(StoreError::NotFound(format!("api key {id} not found")));
        }
        Ok(())
    }

    async fn record_issue(
        &self,
        fingerprint: &str,
        offending_tool: &str,
        analyzed: &AnalyzedRun,
    ) -> Result<IssueRecordOutcome, StoreError> {
        let _guard = self.audit_lock.lock().await;
        let mut tx = self.begin_write().await?;

        let existing = sqlx::query(
            r#"
            SELECT
                fingerprint, department_id, agent_id, primary_failure_code, offending_tool,
                occurrence_count, highest_severity, latest_status, status, resolution_note,
                resolved_at, first_seen, last_seen, affected_users_json, affected_hosts_json,
                latest_run_id, operator_summary
            FROM tracked_issues
            WHERE fingerprint = ?
            "#,
        )
        .bind(fingerprint)
        .fetch_optional(&mut *tx)
        .await?;

        let now = analyzed.run.ended_at;
        let now_str = format_ts(now);
        let severity = analyzed.report.engineering.severity;
        let status = analyzed.report.status;
        let run_id_str = analyzed.run.id.to_string();
        let primary_code_str = analyzed
            .report
            .engineering
            .failure_codes
            .first()
            .map(|c| c.as_str().to_string());

        let outcome = match existing {
            None => {
                let users = vec![analyzed.run.identity.user_id.clone()];
                let hosts = vec![analyzed.run.identity.host_id.clone()];
                let users_json = serde_json::to_string(&users)?;
                let hosts_json = serde_json::to_string(&hosts)?;

                sqlx::query(
                    r#"
                    INSERT INTO tracked_issues (
                        fingerprint, department_id, agent_id, primary_failure_code, offending_tool,
                        occurrence_count, highest_severity, latest_status, status, resolution_note,
                        resolved_at, first_seen, last_seen, affected_users_json, affected_hosts_json,
                        latest_run_id, operator_summary
                    )
                    VALUES (?, ?, ?, ?, ?, 1, ?, ?, 'open', NULL, NULL, ?, ?, ?, ?, ?, ?)
                    "#,
                )
                .bind(fingerprint)
                .bind(&analyzed.run.identity.department_id)
                .bind(&analyzed.run.identity.agent_id)
                .bind(primary_code_str.as_deref())
                .bind(offending_tool)
                .bind(severity_to_str(severity))
                .bind(verdict_status_to_str(status))
                .bind(&now_str)
                .bind(&now_str)
                .bind(&users_json)
                .bind(&hosts_json)
                .bind(&run_id_str)
                .bind(&analyzed.report.operator.what_happened)
                .execute(&mut *tx)
                .await?;

                IssueRecordOutcome {
                    fingerprint: fingerprint.to_string(),
                    occurrence_count: 1,
                    is_new: true,
                    escalated: false,
                    regressed: false,
                }
            }
            Some(row) => {
                let prev_count: i64 = row.try_get("occurrence_count")?;
                let prev_sev = severity_from_str(&row.try_get::<String, _>("highest_severity")?)?;
                let prev_status = verdict_status_from_str(&row.try_get::<String, _>("latest_status")?)?;
                let prev_lifecycle = issue_status_from_str(&row.try_get::<String, _>("status")?)?;
                let prev_last_seen_str: String = row.try_get("last_seen")?;
                let prev_last_seen = parse_ts(&prev_last_seen_str)?;
                let prev_run_id: String = row.try_get("latest_run_id")?;
                let prev_summary: String = row.try_get("operator_summary")?;

                let mut users: BTreeSet<String> =
                    serde_json::from_str::<Vec<String>>(&row.try_get::<String, _>("affected_users_json")?)?
                        .into_iter()
                        .collect();
                users.insert(analyzed.run.identity.user_id.clone());

                let mut hosts: BTreeSet<String> =
                    serde_json::from_str::<Vec<String>>(&row.try_get::<String, _>("affected_hosts_json")?)?
                        .into_iter()
                        .collect();
                hosts.insert(analyzed.run.identity.host_id.clone());

                let new_count = prev_count.saturating_add(1);
                let is_ignored = prev_lifecycle == IssueStatus::Ignored;
                let regressed = prev_lifecycle == IssueStatus::Resolved;
                let next_lifecycle = if regressed {
                    IssueStatus::Open
                } else {
                    prev_lifecycle
                };
                let escalated = !is_ignored && (severity > prev_sev || status > prev_status);
                let highest_sev = prev_sev.max(severity);

                let (next_last_seen, next_status, next_run_id, next_summary) =
                    if now >= prev_last_seen {
                        (
                            now_str,
                            status,
                            run_id_str,
                            analyzed.report.operator.what_happened.clone(),
                        )
                    } else {
                        (prev_last_seen_str, prev_status, prev_run_id, prev_summary)
                    };

                let users_json = serde_json::to_string(&users.into_iter().collect::<Vec<_>>())?;
                let hosts_json = serde_json::to_string(&hosts.into_iter().collect::<Vec<_>>())?;

                sqlx::query(
                    r#"
                    UPDATE tracked_issues
                    SET occurrence_count = ?,
                        highest_severity = ?,
                        latest_status = ?,
                        status = ?,
                        resolved_at = CASE WHEN ? THEN NULL ELSE resolved_at END,
                        last_seen = ?,
                        affected_users_json = ?,
                        affected_hosts_json = ?,
                        latest_run_id = ?,
                        operator_summary = ?
                    WHERE fingerprint = ?
                    "#,
                )
                .bind(new_count)
                .bind(severity_to_str(highest_sev))
                .bind(verdict_status_to_str(next_status))
                .bind(next_lifecycle.as_str())
                .bind(regressed)
                .bind(&next_last_seen)
                .bind(&users_json)
                .bind(&hosts_json)
                .bind(&next_run_id)
                .bind(&next_summary)
                .bind(fingerprint)
                .execute(&mut *tx)
                .await?;

                IssueRecordOutcome {
                    fingerprint: fingerprint.to_string(),
                    occurrence_count: new_count.max(1) as u64,
                    is_new: false,
                    escalated,
                    regressed,
                }
            }
        };

        tx.commit().await?;
        Ok(outcome)
    }

    async fn get_issue(&self, fingerprint: &str) -> Result<Option<TrackedIssue>, StoreError> {
        let row = sqlx::query(
            r#"
            SELECT
                fingerprint, department_id, agent_id, primary_failure_code, offending_tool,
                occurrence_count, highest_severity, latest_status, status, resolution_note,
                resolved_at, triage_classification, triage_note, draft_pr_url,
                first_seen, last_seen, affected_users_json, affected_hosts_json,
                latest_run_id, operator_summary
            FROM tracked_issues
            WHERE fingerprint = ?
            "#,
        )
        .bind(fingerprint)
        .fetch_optional(&self.pool)
        .await?;

        match row {
            Some(r) => Ok(Some(row_to_tracked_issue(&r)?)),
            None => Ok(None),
        }
    }

    async fn list_issues(
        &self,
        department_scope: Option<&str>,
    ) -> Result<Vec<TrackedIssue>, StoreError> {
        let rows = match department_scope {
            Some(dept) => {
                sqlx::query(
                    r#"
                    SELECT
                        fingerprint, department_id, agent_id, primary_failure_code, offending_tool,
                        occurrence_count, highest_severity, latest_status, status, resolution_note,
                        resolved_at, triage_classification, triage_note, draft_pr_url,
                        first_seen, last_seen, affected_users_json, affected_hosts_json,
                        latest_run_id, operator_summary
                    FROM tracked_issues
                    WHERE department_id = ?
                    ORDER BY last_seen DESC
                    "#,
                )
                .bind(dept)
                .fetch_all(&self.pool)
                .await?
            }
            None => {
                sqlx::query(
                    r#"
                    SELECT
                        fingerprint, department_id, agent_id, primary_failure_code, offending_tool,
                        occurrence_count, highest_severity, latest_status, status, resolution_note,
                        resolved_at, triage_classification, triage_note, draft_pr_url,
                        first_seen, last_seen, affected_users_json, affected_hosts_json,
                        latest_run_id, operator_summary
                    FROM tracked_issues
                    ORDER BY last_seen DESC
                    "#,
                )
                .fetch_all(&self.pool)
                .await?
            }
        };

        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            out.push(row_to_tracked_issue(&row)?);
        }
        out.sort_by(|a, b| {
            b.highest_severity
                .cmp(&a.highest_severity)
                .then_with(|| b.occurrence_count.cmp(&a.occurrence_count))
                .then_with(|| b.last_seen.cmp(&a.last_seen))
        });
        Ok(out)
    }

    async fn update_issue_status(
        &self,
        fingerprint: &str,
        status: IssueStatus,
        resolution_note: Option<&str>,
        department_scope: Option<&str>,
    ) -> Result<Option<TrackedIssue>, StoreError> {
        let existing = self.get_issue(fingerprint).await?;
        let Some(issue) = existing else {
            return Ok(None);
        };
        if let Some(dept) = department_scope {
            if issue.department_id != dept {
                return Ok(None);
            }
        }

        let resolved_at = if status == IssueStatus::Resolved {
            Some(format_ts(Utc::now()))
        } else {
            None
        };

        sqlx::query(
            r#"
            UPDATE tracked_issues
            SET status = ?,
                resolution_note = COALESCE(?, resolution_note),
                resolved_at = ?
            WHERE fingerprint = ?
            "#,
        )
        .bind(status.as_str())
        .bind(resolution_note)
        .bind(resolved_at.as_deref())
        .bind(fingerprint)
        .execute(&self.pool)
        .await?;

        self.get_issue(fingerprint).await
    }

    async fn record_triage_note(
        &self,
        fingerprint: &str,
        classification: TriageClassification,
        note: &str,
        draft_pr_url: Option<&str>,
        department_scope: Option<&str>,
    ) -> Result<Option<TrackedIssue>, StoreError> {
        let existing = self.get_issue(fingerprint).await?;
        let Some(issue) = existing else {
            return Ok(None);
        };
        if let Some(dept) = department_scope {
            if issue.department_id != dept {
                return Ok(None);
            }
        }

        // Draft PR circuit breaker: allow at most 1 active Draft PR per fingerprint
        // while the issue is open so automated coding agents cannot spam duplicate PRs.
        if let (Some(existing_pr), Some(incoming_pr)) = (
            issue.draft_pr_url.as_deref().filter(|s| !s.trim().is_empty()),
            draft_pr_url.filter(|s| !s.trim().is_empty()),
        ) {
            if existing_pr != incoming_pr {
                return Err(StoreError::Conflict(format!(
                    "issue '{fingerprint}' already has an active Draft PR ({existing_pr}); circuit breaker prevents duplicate Draft PRs"
                )));
            }
        }

        sqlx::query(
            r#"
            UPDATE tracked_issues
            SET triage_classification = ?,
                triage_note = ?,
                draft_pr_url = COALESCE(?, draft_pr_url)
            WHERE fingerprint = ?
            "#,
        )
        .bind(classification.as_str())
        .bind(note)
        .bind(draft_pr_url.filter(|s| !s.trim().is_empty()))
        .bind(fingerprint)
        .execute(&self.pool)
        .await?;

        self.get_issue(fingerprint).await
    }

    async fn add_suppression_rule(&self, rule: &SuppressionRule) -> Result<(), StoreError> {
        let code_str = rule.failure_code.as_str();
        // Deduplicate identical (department_id, agent_id, failure_code, tool_name) rules.
        let exists: i64 = sqlx::query_scalar(
            r#"
            SELECT COUNT(*) FROM suppression_rules
            WHERE department_id = ? AND agent_id = ? AND failure_code = ?
              AND COALESCE(tool_name, '') = COALESCE(?, '')
            "#,
        )
        .bind(&rule.department_id)
        .bind(&rule.agent_id)
        .bind(code_str)
        .bind(rule.tool_name.as_deref())
        .fetch_one(&self.pool)
        .await?;

        if exists > 0 {
            return Ok(());
        }

        sqlx::query(
            r#"
            INSERT INTO suppression_rules (
                id, department_id, agent_id, failure_code, tool_name, reason, created_by, created_at
            )
            VALUES (?, ?, ?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind(rule.id.to_string())
        .bind(&rule.department_id)
        .bind(&rule.agent_id)
        .bind(code_str)
        .bind(rule.tool_name.as_deref())
        .bind(&rule.reason)
        .bind(&rule.created_by)
        .bind(format_ts(rule.created_at))
        .execute(&self.pool)
        .await?;

        Ok(())
    }

    async fn list_suppression_rules(
        &self,
        department_scope: Option<&str>,
        agent_id: Option<&str>,
    ) -> Result<Vec<SuppressionRule>, StoreError> {
        let mut qb = QueryBuilder::<Sqlite>::new(
            "SELECT id, department_id, agent_id, failure_code, tool_name, reason, created_by, created_at FROM suppression_rules WHERE 1=1",
        );
        if let Some(dept) = department_scope {
            qb.push(" AND department_id = ").push_bind(dept);
        }
        if let Some(agent) = agent_id {
            qb.push(" AND agent_id = ").push_bind(agent);
        }
        qb.push(" ORDER BY created_at DESC");

        let rows = qb.build().fetch_all(&self.pool).await?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let id_str: String = row.try_get("id")?;
            let id = Uuid::parse_str(&id_str)
                .map_err(|e| StoreError::InvalidInput(format!("invalid suppression rule id: {e}")))?;
            let code_str: String = row.try_get("failure_code")?;
            let failure_code: FailureCode = serde_json::from_str(&format!("\"{code_str}\""))
                .map_err(|e| StoreError::InvalidInput(format!("invalid failure_code: {e}")))?;
            out.push(SuppressionRule {
                id,
                department_id: row.try_get("department_id")?,
                agent_id: row.try_get("agent_id")?,
                failure_code,
                tool_name: row.try_get("tool_name")?,
                reason: row.try_get("reason")?,
                created_by: row.try_get("created_by")?,
                created_at: parse_ts(&row.try_get::<String, _>("created_at")?)?,
            });
        }
        Ok(out)
    }

    async fn delete_suppression_rule(
        &self,
        id: Uuid,
        department_scope: Option<&str>,
    ) -> Result<bool, StoreError> {
        let affected = match department_scope {
            Some(dept) => {
                sqlx::query("DELETE FROM suppression_rules WHERE id = ? AND department_id = ?")
                    .bind(id.to_string())
                    .bind(dept)
                    .execute(&self.pool)
                    .await?
                    .rows_affected()
            }
            None => {
                sqlx::query("DELETE FROM suppression_rules WHERE id = ?")
                    .bind(id.to_string())
                    .execute(&self.pool)
                    .await?
                    .rows_affected()
            }
        };
        Ok(affected > 0)
    }

    async fn storage_stats(&self) -> Result<StorageStats, StoreError> {
        let page_count: i64 = sqlx::query_scalar("PRAGMA page_count")
            .fetch_one(&self.pool)
            .await?;
        let page_size: i64 = sqlx::query_scalar("PRAGMA page_size")
            .fetch_one(&self.pool)
            .await?;
        let journal_mode: String = sqlx::query_scalar("PRAGMA journal_mode")
            .fetch_one(&self.pool)
            .await
            .unwrap_or_else(|_| "unknown".to_string());
        let run_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM runs")
            .fetch_one(&self.pool)
            .await?;
        let pending_outbox_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM sync_outbox WHERE synced_at IS NULL")
                .fetch_one(&self.pool)
                .await?;
        let audit_event_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM audit_events")
            .fetch_one(&self.pool)
            .await?;

        Ok(StorageStats {
            db_size_bytes: (page_count.max(0) as u64).saturating_mul(page_size.max(0) as u64),
            run_count: run_count.max(0) as u64,
            pending_outbox_count: pending_outbox_count.max(0) as u64,
            audit_event_count: audit_event_count.max(0) as u64,
            journal_mode,
        })
    }

    async fn prune_retention(
        &self,
        max_age_days: Option<u32>,
        max_db_bytes: Option<u64>,
    ) -> Result<PruneReport, StoreError> {
        let mut report = PruneReport::default();

        // 1. Prune runs and already-synced outbox entries older than max_age_days in bounded batches.
        //    Audit events (`audit_events`) are NEVER deleted so the SHA-256 hash chain stays intact.
        if let Some(days) = max_age_days.filter(|&d| d > 0) {
            let cutoff = format_ts(Utc::now() - chrono::Duration::days(i64::from(days)));

            loop {
                let deleted_runs = sqlx::query(
                    r#"
                    DELETE FROM runs
                    WHERE id IN (
                        SELECT id FROM runs
                        WHERE started_at < ?
                        ORDER BY started_at ASC
                        LIMIT 500
                    )
                    "#,
                )
                .bind(&cutoff)
                .execute(&self.pool)
                .await?
                .rows_affected();

                report.runs_pruned_by_age =
                    report.runs_pruned_by_age.saturating_add(deleted_runs);
                if deleted_runs < 500 {
                    break;
                }
            }

            let deleted_outbox = sqlx::query(
                "DELETE FROM sync_outbox WHERE synced_at IS NOT NULL AND synced_at < ?",
            )
            .bind(&cutoff)
            .execute(&self.pool)
            .await?
            .rows_affected();
            report.synced_outbox_pruned = deleted_outbox;
        }

        // 2. Enforce max_db_bytes by evicting oldest runs in bounded batches and reclaiming pages.
        if let Some(limit_bytes) = max_db_bytes.filter(|&b| b > 0) {
            for _ in 0..20 {
                let stats = self.storage_stats().await?;
                if stats.db_size_bytes <= limit_bytes || stats.run_count == 0 {
                    break;
                }
                let deleted = sqlx::query(
                    r#"
                    DELETE FROM runs
                    WHERE id IN (
                        SELECT id FROM runs
                        ORDER BY started_at ASC
                        LIMIT 200
                    )
                    "#,
                )
                .execute(&self.pool)
                .await?
                .rows_affected();

                report.runs_pruned_by_size = report.runs_pruned_by_size.saturating_add(deleted);
                if deleted == 0 {
                    break;
                }
                let _ = sqlx::query("VACUUM").execute(&self.pool).await;
            }
        }

        if report.runs_pruned_by_age > 0
            || report.runs_pruned_by_size > 0
            || report.synced_outbox_pruned > 0
        {
            let _ = sqlx::query("PRAGMA wal_checkpoint(TRUNCATE)")
                .execute(&self.pool)
                .await;
        }

        report.db_size_bytes_after = self.storage_stats().await?.db_size_bytes;
        Ok(report)
    }

    async fn delete_sample_runs(&self) -> Result<fm_core::SampleRunsRemoved, StoreError> {
        // The issues first, while the runs that opened them can still be found. A sample's
        // issue is never shared with a real run, so the issue's latest run says whose it is.
        let issues = sqlx::query(
            "DELETE FROM tracked_issues WHERE latest_run_id IN (SELECT id FROM runs WHERE is_sample = 1)",
        )
        .execute(&self.pool)
        .await?
        .rows_affected();
        // Notes on a run go with it: `run_feedback` rows are deleted by the foreign key.
        let runs = sqlx::query("DELETE FROM runs WHERE is_sample = 1")
            .execute(&self.pool)
            .await?
            .rows_affected();
        Ok(fm_core::SampleRunsRemoved { runs, issues })
    }

    async fn count_sample_runs(&self) -> Result<u64, StoreError> {
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM runs WHERE is_sample = 1")
            .fetch_one(&self.pool)
            .await?;
        Ok(count.max(0) as u64)
    }

    async fn get_integration_settings(&self) -> Result<IntegrationSettings, StoreError> {
        let raw: Option<String> = sqlx::query_scalar(
            "SELECT settings_json FROM integration_settings WHERE singleton_id = 1",
        )
        .fetch_optional(&self.pool)
        .await?;

        match raw {
            Some(json_str) => Ok(serde_json::from_str(&json_str)?),
            None => Ok(IntegrationSettings::default()),
        }
    }

    async fn save_integration_settings(
        &self,
        settings: &IntegrationSettings,
    ) -> Result<(), StoreError> {
        let json_str = serde_json::to_string(settings)?;
        let now = format_ts(Utc::now());
        sqlx::query(
            r#"
            INSERT INTO integration_settings (singleton_id, settings_json, updated_at)
            VALUES (1, ?, ?)
            ON CONFLICT(singleton_id) DO UPDATE SET
                settings_json = excluded.settings_json,
                updated_at = excluded.updated_at
            "#,
        )
        .bind(&json_str)
        .bind(&now)
        .execute(&self.pool)
        .await?;
        Ok(())
    }
}

impl SqliteStore {
    /// Starts a transaction that takes the write lock up front.
    ///
    /// Every write path here reads and then writes. A deferred transaction that does that
    /// fails with "database is locked" as soon as another writer commits in between, and
    /// `busy_timeout` does not apply to that case. `BEGIN IMMEDIATE` waits for the lock instead.
    async fn begin_write(&self) -> Result<sqlx::Transaction<'static, Sqlite>, StoreError> {
        Ok(self.pool.begin_with("BEGIN IMMEDIATE").await?)
    }

    async fn insert_run_immutable(
        &self,
        analyzed: &AnalyzedRun,
        allow_same_dept_noop: bool,
    ) -> Result<bool, StoreError> {
        let run = &analyzed.run;
        let report = &analyzed.report;

        let id = run.id.to_string();
        let started_at = format_ts(run.started_at);
        let ended_at = format_ts(run.ended_at);
        let duration_ms = run.duration_ms();
        let run_status = run_status_to_str(run.status);
        let verdict_status = verdict_status_to_str(report.status);
        let severity = severity_to_str(report.engineering.severity);
        let confidence = report.engineering.confidence;
        let failure_codes_json = serde_json::to_string(&report.engineering.failure_codes)?;
        let output_item_count = run.output_item_count.map(u64_to_i64).transpose()?;
        let tool_call_count = u64_to_i64(run.tool_call_count() as u64)?;
        let token_count = run.token_count.map(u64_to_i64).transpose()?;
        let secrets_scrubbed = i64::from(run.redaction_summary.secrets_scrubbed);
        let has_critic = analyzed.critic.is_some();
        let analyzed_json = serde_json::to_string(analyzed)?;
        let now = format_ts(Utc::now());

        let mut tx = self.begin_write().await?;

        if let Some(existing) =
            sqlx::query("SELECT department_id FROM runs WHERE id = ?")
                .bind(&id)
                .fetch_optional(&mut *tx)
                .await?
        {
            let existing_dept: String = existing.try_get("department_id")?;
            if existing_dept != run.identity.department_id {
                return Err(StoreError::Conflict(format!(
                    "run id {} already exists in another department",
                    run.id
                )));
            }
            if allow_same_dept_noop {
                return Ok(false);
            }
            return Err(StoreError::Conflict(format!(
                "run id {} already exists; run history is immutable",
                run.id
            )));
        }

        sqlx::query(
            r#"
            INSERT INTO runs (
                id, department_id, user_id, host_id, agent_id, deployment_mode,
                agent_version, model, started_at, ended_at, duration_ms,
                run_status, verdict_status, severity, confidence,
                badge, operator_what_happened, failure_codes_json,
                output_item_count, tool_call_count, token_count,
                secrets_scrubbed, has_critic, analyzed_json, created_at, updated_at,
                is_sample
            )
            VALUES (
                ?, ?, ?, ?, ?, ?,
                ?, ?, ?, ?, ?,
                ?, ?, ?, ?,
                ?, ?, ?,
                ?, ?, ?,
                ?, ?, ?, ?, ?,
                ?
            )
            "#,
        )
        .bind(&id)
        .bind(&run.identity.department_id)
        .bind(&run.identity.user_id)
        .bind(&run.identity.host_id)
        .bind(&run.identity.agent_id)
        .bind(deployment_mode_to_str(run.identity.deployment_mode))
        .bind(&run.identity.agent_version)
        .bind(&run.identity.model)
        .bind(&started_at)
        .bind(&ended_at)
        .bind(duration_ms)
        .bind(run_status)
        .bind(verdict_status)
        .bind(severity)
        .bind(confidence)
        .bind(&report.operator.badge)
        .bind(&report.operator.what_happened)
        .bind(&failure_codes_json)
        .bind(output_item_count)
        .bind(tool_call_count)
        .bind(token_count)
        .bind(secrets_scrubbed)
        .bind(has_critic)
        .bind(&analyzed_json)
        .bind(&now)
        .bind(&now)
        .bind(run.sample)
        .execute(&mut *tx)
        .await?;

        tx.commit().await?;
        Ok(true)
    }
}

fn row_to_tracked_issue(row: &SqliteRow) -> Result<TrackedIssue, StoreError> {
    let primary_code_opt: Option<String> = row.try_get("primary_failure_code")?;
    let primary_failure_code = match primary_code_opt {
        Some(s) => serde_json::from_str::<FailureCode>(&format!("\"{s}\"")).ok(),
        None => None,
    };
    let occurrence_count: i64 = row.try_get("occurrence_count")?;
    let latest_run_id_str: String = row.try_get("latest_run_id")?;
    let latest_run_id = Uuid::parse_str(&latest_run_id_str)
        .map_err(|e| StoreError::InvalidInput(format!("invalid issue latest_run_id: {e}")))?;

    let status_str: String = row.try_get("status").unwrap_or_else(|_| "open".to_string());
    let resolution_note: Option<String> = row.try_get("resolution_note").ok().flatten();
    let resolved_at_str: Option<String> = row.try_get("resolved_at").ok().flatten();
    let resolved_at = match resolved_at_str {
        Some(s) if !s.trim().is_empty() => Some(parse_ts(&s)?),
        _ => None,
    };
    let triage_classification = row
        .try_get::<Option<String>, _>("triage_classification")
        .ok()
        .flatten()
        .and_then(|s| serde_json::from_str::<TriageClassification>(&format!("\"{s}\"")).ok());
    let triage_note: Option<String> = row.try_get("triage_note").ok().flatten();
    let draft_pr_url: Option<String> = row.try_get("draft_pr_url").ok().flatten();

    Ok(TrackedIssue {
        fingerprint: row.try_get("fingerprint")?,
        department_id: row.try_get("department_id")?,
        agent_id: row.try_get("agent_id")?,
        primary_failure_code,
        offending_tool: row.try_get("offending_tool")?,
        occurrence_count: occurrence_count.max(0) as u64,
        highest_severity: severity_from_str(&row.try_get::<String, _>("highest_severity")?)?,
        latest_status: verdict_status_from_str(&row.try_get::<String, _>("latest_status")?)?,
        status: issue_status_from_str(&status_str)?,
        resolution_note,
        resolved_at,
        triage_classification,
        triage_note,
        draft_pr_url,
        first_seen: parse_ts(&row.try_get::<String, _>("first_seen")?)?,
        last_seen: parse_ts(&row.try_get::<String, _>("last_seen")?)?,
        affected_users: serde_json::from_str(&row.try_get::<String, _>("affected_users_json")?)?,
        affected_hosts: serde_json::from_str(&row.try_get::<String, _>("affected_hosts_json")?)?,
        latest_run_id,
        operator_summary: row.try_get("operator_summary")?,
    })
}

fn issue_status_from_str(s: &str) -> Result<IssueStatus, StoreError> {
    match s.trim().to_ascii_lowercase().as_str() {
        "open" => Ok(IssueStatus::Open),
        "resolved" => Ok(IssueStatus::Resolved),
        "ignored" => Ok(IssueStatus::Ignored),
        other => Err(StoreError::InvalidInput(format!(
            "unknown issue status: {other}"
        ))),
    }
}

struct AgentAccumulator {
    seen_local: bool,
    seen_cloud: bool,
    seen_hub_synced: bool,
    hosts: BTreeSet<String>,
    total_runs: u64,
    healthy_runs: u64,
    nothing_to_check_runs: u64,
    caveat_runs: u64,
    silent_failure_runs: u64,
    secrets_scrubbed: u64,
    output_sum: u128,
    output_samples: u64,
    last_seen_at: DateTime<Utc>,
}

impl AgentAccumulator {
    fn new(seen_at: DateTime<Utc>) -> Self {
        Self {
            seen_local: false,
            seen_cloud: false,
            seen_hub_synced: false,
            hosts: BTreeSet::new(),
            total_runs: 0,
            healthy_runs: 0,
            nothing_to_check_runs: 0,
            caveat_runs: 0,
            silent_failure_runs: 0,
            secrets_scrubbed: 0,
            output_sum: 0,
            output_samples: 0,
            last_seen_at: seen_at,
        }
    }

    fn record(
        &mut self,
        mode: DeploymentMode,
        host_id: String,
        verdict: VerdictStatus,
        secrets: u64,
        output_count: Option<u64>,
        seen_at: DateTime<Utc>,
    ) {
        match mode {
            DeploymentMode::Local => self.seen_local = true,
            DeploymentMode::Cloud => self.seen_cloud = true,
            DeploymentMode::HubSynced => self.seen_hub_synced = true,
        }
        self.hosts.insert(host_id);
        self.total_runs += 1;
        match verdict {
            VerdictStatus::Healthy => self.healthy_runs += 1,
            VerdictStatus::Caveat => self.caveat_runs += 1,
            VerdictStatus::SilentFailure => self.silent_failure_runs += 1,
        }
        self.secrets_scrubbed = self.secrets_scrubbed.saturating_add(secrets);
        if let Some(count) = output_count {
            self.output_sum += u128::from(count);
            self.output_samples += 1;
        }
        if seen_at > self.last_seen_at {
            self.last_seen_at = seen_at;
        }
    }

    fn into_summary(self, department_id: String, agent_id: String) -> AgentFleetSummary {
        let mut deployment_modes = Vec::with_capacity(3);
        if self.seen_local {
            deployment_modes.push(DeploymentMode::Local);
        }
        if self.seen_cloud {
            deployment_modes.push(DeploymentMode::Cloud);
        }
        if self.seen_hub_synced {
            deployment_modes.push(DeploymentMode::HubSynced);
        }

        let avg_output_count = if self.output_samples > 0 {
            Some(self.output_sum as f64 / self.output_samples as f64)
        } else {
            None
        };

        AgentFleetSummary {
            agent_id,
            department_id,
            sample: false,
            deployment_modes,
            hosts: self.hosts.into_iter().collect(),
            total_runs: self.total_runs,
            healthy_runs: self.healthy_runs,
            verified_runs: self.healthy_runs - self.nothing_to_check_runs,
            nothing_to_check_runs: self.nothing_to_check_runs,
            caveat_runs: self.caveat_runs,
            silent_failure_runs: self.silent_failure_runs,
            secrets_scrubbed: self.secrets_scrubbed,
            avg_output_count,
            last_seen_at: self.last_seen_at,
        }
    }
}

fn row_to_run_summary(row: &SqliteRow) -> Result<RunSummary, StoreError> {
    let id_str: String = row.try_get("id")?;
    let department_id: String = row.try_get("department_id")?;
    let user_id: String = row.try_get("user_id")?;
    let host_id: String = row.try_get("host_id")?;
    let agent_id: String = row.try_get("agent_id")?;
    let deployment_mode_str: String = row.try_get("deployment_mode")?;
    let agent_version: Option<String> = row.try_get("agent_version")?;
    let model: Option<String> = row.try_get("model")?;
    let started_at_str: String = row.try_get("started_at")?;
    let ended_at_str: String = row.try_get("ended_at")?;
    let duration_ms: i64 = row.try_get("duration_ms")?;
    let run_status_str: String = row.try_get("run_status")?;
    let verdict_status_str: String = row.try_get("verdict_status")?;
    let badge: String = row.try_get("badge")?;
    let sample: bool = row.try_get("is_sample")?;
    let operator_what_happened: String = row.try_get("operator_what_happened")?;
    let operator_what_happened = if sample {
        operator_what_happened
    } else {
        fm_core::without_sample_label(&operator_what_happened).to_string()
    };
    let failure_codes_json: String = row.try_get("failure_codes_json")?;
    let severity_str: String = row.try_get("severity")?;
    let confidence: f64 = row.try_get("confidence")?;
    let output_item_count: Option<i64> = row.try_get("output_item_count")?;
    let secrets_scrubbed_i64: i64 = row.try_get("secrets_scrubbed")?;
    let has_critic: bool = row.try_get("has_critic")?;
    let feedback_count_i64: i64 = row.try_get("feedback_count")?;
    // Null on a run recorded before coverage was counted.
    let coverage_json: Option<String> = row.try_get("coverage_json")?;
    let coverage = coverage_json.and_then(|json| serde_json::from_str::<RunCoverage>(&json).ok());

    let failure_codes: Vec<FailureCode> = serde_json::from_str(&failure_codes_json)?;

    Ok(RunSummary {
        run_id: parse_uuid(&id_str)?,
        identity: RunIdentity {
            department_id,
            user_id,
            host_id,
            agent_id,
            deployment_mode: deployment_mode_from_str(&deployment_mode_str)?,
            agent_version,
            model,
        },
        started_at: parse_ts(&started_at_str)?,
        ended_at: parse_ts(&ended_at_str)?,
        duration_ms,
        run_status: run_status_from_str(&run_status_str)?,
        verdict_status: verdict_status_from_str(&verdict_status_str)?,
        badge,
        operator_what_happened,
        failure_codes,
        severity: severity_from_str(&severity_str)?,
        confidence,
        output_item_count: output_item_count.map(i64_to_u64).transpose()?,
        secrets_scrubbed: i64_to_u32(secrets_scrubbed_i64)?,
        has_critic,
        feedback_count: i64_to_u32(feedback_count_i64)?,
        coverage,
        sample,
    })
}

fn row_to_outbox_item(row: &SqliteRow) -> Result<OutboxItem, StoreError> {
    let id_str: String = row.try_get("id")?;
    let run_id_str: String = row.try_get("run_id")?;
    let payload_json: String = row.try_get("payload_json")?;
    let attempts_i64: i64 = row.try_get("attempts")?;
    let last_error: Option<String> = row.try_get("last_error")?;
    let created_at_str: String = row.try_get("created_at")?;
    let synced_at_str: Option<String> = row.try_get("synced_at")?;

    Ok(OutboxItem {
        id: parse_uuid(&id_str)?,
        run_id: parse_uuid(&run_id_str)?,
        payload_json,
        attempts: i64_to_u32(attempts_i64)?,
        last_error,
        created_at: parse_ts(&created_at_str)?,
        synced_at: synced_at_str.as_deref().map(parse_ts).transpose()?,
    })
}

fn row_to_audit_event(row: &SqliteRow) -> Result<AuditEvent, StoreError> {
    let seq: i64 = row.try_get("seq")?;
    let id_str: String = row.try_get("id")?;
    let timestamp_str: String = row.try_get("timestamp")?;
    let actor: String = row.try_get("actor")?;
    let department_id: Option<String> = row.try_get("department_id")?;
    let action: String = row.try_get("action")?;
    let resource_type: String = row.try_get("resource_type")?;
    let resource_id: String = row.try_get("resource_id")?;
    let details_json: String = row.try_get("details_json")?;
    let prev_hash: String = row.try_get("prev_hash")?;
    let hash: String = row.try_get("hash")?;

    let details: serde_json::Value = serde_json::from_str(&details_json)?;

    Ok(AuditEvent {
        id: parse_uuid(&id_str)?,
        seq,
        timestamp: parse_ts(&timestamp_str)?,
        actor,
        department_id,
        action,
        resource_type,
        resource_id,
        details,
        prev_hash,
        hash,
    })
}

fn row_to_api_key_record(row: &SqliteRow) -> Result<ApiKeyRecord, StoreError> {
    let id_str: String = row.try_get("id")?;
    let name: String = row.try_get("name")?;
    let key_hash: String = row.try_get("key_hash")?;
    let department_id: Option<String> = row.try_get("department_id")?;
    let scopes_json: String = row.try_get("scopes_json")?;
    let created_at_str: String = row.try_get("created_at")?;
    let revoked_at_str: Option<String> = row.try_get("revoked_at")?;

    let scopes: Vec<RoleScope> = serde_json::from_str(&scopes_json)?;

    Ok(ApiKeyRecord {
        id: parse_uuid(&id_str)?,
        name,
        key_hash,
        department_id,
        scopes,
        created_at: parse_ts(&created_at_str)?,
        revoked_at: revoked_at_str.as_deref().map(parse_ts).transpose()?,
    })
}

fn format_ts(dt: DateTime<Utc>) -> String {
    dt.to_rfc3339_opts(SecondsFormat::Nanos, true)
}

fn parse_ts(s: &str) -> Result<DateTime<Utc>, StoreError> {
    DateTime::parse_from_rfc3339(s)
        .map(|dt| dt.with_timezone(&Utc))
        .map_err(|e| StoreError::InvalidInput(format!("invalid RFC3339 timestamp '{s}': {e}")))
}

fn parse_uuid(s: &str) -> Result<Uuid, StoreError> {
    Uuid::parse_str(s)
        .map_err(|e| StoreError::InvalidInput(format!("invalid UUID '{s}': {e}")))
}

fn u64_to_i64(v: u64) -> Result<i64, StoreError> {
    i64::try_from(v)
        .map_err(|_| StoreError::InvalidInput(format!("integer {v} exceeds SQLite i64 range")))
}

fn i64_to_u64(v: i64) -> Result<u64, StoreError> {
    u64::try_from(v)
        .map_err(|_| StoreError::InvalidInput(format!("negative integer {v} invalid for u64")))
}

fn i64_to_u32(v: i64) -> Result<u32, StoreError> {
    u32::try_from(v)
        .map_err(|_| StoreError::InvalidInput(format!("integer {v} out of range for u32")))
}

fn deployment_mode_to_str(mode: DeploymentMode) -> &'static str {
    match mode {
        DeploymentMode::Local => "local",
        DeploymentMode::Cloud => "cloud",
        DeploymentMode::HubSynced => "hub_synced",
    }
}

fn deployment_mode_from_str(s: &str) -> Result<DeploymentMode, StoreError> {
    match s {
        "local" => Ok(DeploymentMode::Local),
        "cloud" => Ok(DeploymentMode::Cloud),
        "hub_synced" => Ok(DeploymentMode::HubSynced),
        other => Err(StoreError::InvalidInput(format!(
            "unknown deployment_mode: {other}"
        ))),
    }
}

fn run_status_to_str(status: RunStatus) -> &'static str {
    match status {
        RunStatus::Ok => "ok",
        RunStatus::Error => "error",
        RunStatus::Cancelled => "cancelled",
        RunStatus::Timeout => "timeout",
    }
}

fn run_status_from_str(s: &str) -> Result<RunStatus, StoreError> {
    match s {
        "ok" => Ok(RunStatus::Ok),
        "error" => Ok(RunStatus::Error),
        "cancelled" => Ok(RunStatus::Cancelled),
        "timeout" => Ok(RunStatus::Timeout),
        other => Err(StoreError::InvalidInput(format!(
            "unknown run_status: {other}"
        ))),
    }
}

fn verdict_status_to_str(status: VerdictStatus) -> &'static str {
    match status {
        VerdictStatus::Healthy => "healthy",
        VerdictStatus::Caveat => "caveat",
        VerdictStatus::SilentFailure => "silent_failure",
    }
}

fn verdict_status_from_str(s: &str) -> Result<VerdictStatus, StoreError> {
    match s {
        "healthy" => Ok(VerdictStatus::Healthy),
        "caveat" => Ok(VerdictStatus::Caveat),
        "silent_failure" => Ok(VerdictStatus::SilentFailure),
        other => Err(StoreError::InvalidInput(format!(
            "unknown verdict_status: {other}"
        ))),
    }
}

fn severity_to_str(sev: Severity) -> &'static str {
    match sev {
        Severity::Info => "info",
        Severity::Low => "low",
        Severity::Medium => "medium",
        Severity::High => "high",
        Severity::Critical => "critical",
    }
}

fn severity_from_str(s: &str) -> Result<Severity, StoreError> {
    match s {
        "info" => Ok(Severity::Info),
        "low" => Ok(Severity::Low),
        "medium" => Ok(Severity::Medium),
        "high" => Ok(Severity::High),
        "critical" => Ok(Severity::Critical),
        other => Err(StoreError::InvalidInput(format!(
            "unknown severity: {other}"
        ))),
    }
}

fn feedback_kind_to_str(kind: &FeedbackKind) -> &'static str {
    match kind {
        FeedbackKind::ConfirmFailure => "confirm_failure",
        FeedbackKind::ExpectedBehavior => "expected_behavior",
        FeedbackKind::EscalateToEngineering => "escalate_to_engineering",
    }
}

fn feedback_kind_from_str(s: &str) -> Result<FeedbackKind, StoreError> {
    match s {
        "confirm_failure" => Ok(FeedbackKind::ConfirmFailure),
        "expected_behavior" => Ok(FeedbackKind::ExpectedBehavior),
        "escalate_to_engineering" => Ok(FeedbackKind::EscalateToEngineering),
        other => Err(StoreError::InvalidInput(format!(
            "unknown feedback_kind: {other}"
        ))),
    }
}

fn risk_tier_to_str(tier: RiskTier) -> &'static str {
    match tier {
        RiskTier::Low => "low",
        RiskTier::Medium => "medium",
        RiskTier::High => "high",
        RiskTier::Critical => "critical",
    }
}

fn data_classification_to_str(cls: DataClassification) -> &'static str {
    match cls {
        DataClassification::Standard => "standard",
        DataClassification::Restricted => "restricted",
        DataClassification::Critical => "critical",
    }
}
