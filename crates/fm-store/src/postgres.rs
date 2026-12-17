//! PostgreSQL / Supabase implementation of [`Store`].
//!
//! Designed for zero-friction Supabase & VPC PostgreSQL deployment:
//! - Automatically runs idempotent schema initialization (`001_init_postgres.sql`) on startup.
//! - Disables prepared statement caching (`statement_cache_capacity(0)`) so it works cleanly
//!   through Supabase's PgBouncer Transaction Pooler (port 6543) as well as direct Postgres (port 5432).
//! - Uses a Postgres transaction-scoped advisory lock (`pg_advisory_xact_lock`) for multi-replica
//!   safe SHA-256 hash-chained `audit_events` appends.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::str::FromStr;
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
use serde_json::Value;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions, PgRow};
use sqlx::{PgPool, Postgres, QueryBuilder, Row};
use uuid::Uuid;

use crate::crypto::{compute_audit_hash, GENESIS_AUDIT_HASH};
use crate::error::StoreError;
use crate::traits::{DailyRunCount, Store};

const MIGRATION_PG_001: &str = include_str!("../migrations/001_init_postgres.sql");

/// Advisory lock key for multi-replica safe audit chain & issue fingerprint updates.
const AUDIT_ADVISORY_LOCK_KEY: i64 = 0x464D_4155_4449_5401;

/// PostgreSQL / Supabase-backed implementation of [`Store`].
#[derive(Clone, Debug)]
pub struct PostgresStore {
    pool: PgPool,
}

impl PostgresStore {
    /// Connects to PostgreSQL or Supabase using a standard `postgresql://` / `postgres://` URL
    /// and applies the idempotent schema automatically.
    pub async fn connect(database_url: &str) -> Result<Self, StoreError> {
        let trimmed = database_url.trim();
        if trimmed.is_empty() {
            return Err(StoreError::InvalidInput(
                "postgres database_url must not be empty".to_string(),
            ));
        }

        // Disable statement cache so Supabase PgBouncer Transaction Pooler (port 6543) works out of the box.
        let options = PgConnectOptions::from_str(trimmed)?.statement_cache_capacity(0);

        let pool = PgPoolOptions::new()
            .max_connections(10)
            .acquire_timeout(Duration::from_secs(10))
            .idle_timeout(Some(Duration::from_secs(300)))
            .connect_with(options)
            .await?;

        // Apply the idempotent schema as one simple-protocol batch, which also works through PgBouncer.
        sqlx::raw_sql(MIGRATION_PG_001).execute(&pool).await?;

        Ok(Self { pool })
    }

    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    async fn insert_run_immutable(
        &self,
        analyzed: &AnalyzedRun,
        allow_same_dept_noop: bool,
    ) -> Result<bool, StoreError> {
        let run = &analyzed.run;
        let report = &analyzed.report;

        let existing_dept: Option<String> =
            sqlx::query_scalar("SELECT department_id FROM runs WHERE id = $1")
                .bind(run.id)
                .persistent(false).fetch_optional(&self.pool)
                .await?;

        if let Some(existing) = existing_dept {
            if existing != run.identity.department_id {
                return Err(StoreError::Conflict(format!(
                    "run '{}' already exists in another department",
                    run.id
                )));
            }
            if allow_same_dept_noop {
                return Ok(false);
            }
            return Err(StoreError::Conflict(format!(
                "run '{}' already exists; run history is immutable",
                run.id
            )));
        }

        let failure_codes_json = serde_json::to_value(&report.engineering.failure_codes)?;
        let payload_json = serde_json::to_value(analyzed)?;

        sqlx::query(
            r#"
            INSERT INTO runs (
                id, department_id, user_id, host_id, agent_id, deployment_mode,
                agent_version, model, started_at, ended_at, duration_ms,
                run_status, verdict_status, severity, confidence, output_item_count,
                tool_call_count, token_count, secrets_scrubbed, critic_invoked,
                failure_codes_json, operator_badge, operator_what_happened,
                payload_json, is_sample
            )
            VALUES (
                $1, $2, $3, $4, $5, $6,
                $7, $8, $9, $10, $11,
                $12, $13, $14, $15, $16,
                $17, $18, $19, $20,
                $21, $22, $23,
                $24, $25
            )
            "#,
        )
        .bind(run.id)
        .bind(&run.identity.department_id)
        .bind(&run.identity.user_id)
        .bind(&run.identity.host_id)
        .bind(&run.identity.agent_id)
        .bind(deployment_mode_to_str(run.identity.deployment_mode))
        .bind(run.identity.agent_version.as_deref())
        .bind(run.identity.model.as_deref())
        .bind(run.started_at)
        .bind(run.ended_at)
        .bind(run.duration_ms())
        .bind(run_status_to_str(run.status))
        .bind(verdict_status_to_str(report.status))
        .bind(severity_to_str(report.engineering.severity))
        .bind(report.engineering.confidence)
        .bind(run.output_item_count.map(|v| v as i64))
        .bind(run.tool_call_count() as i64)
        .bind(run.token_count.map(|v| v as i64))
        .bind(run.redaction_summary.secrets_scrubbed as i64)
        .bind(analyzed.critic.is_some())
        .bind(sqlx::types::Json(failure_codes_json))
        .bind(&report.operator.badge)
        .bind(&report.operator.what_happened)
        .bind(sqlx::types::Json(payload_json))
        .bind(run.sample)
        .persistent(false).execute(&self.pool)
        .await?;

        Ok(true)
    }
}

#[async_trait]
impl Store for PostgresStore {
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
        let row: Option<(sqlx::types::Json<Value>, bool)> = match department_scope {
            Some(dept) => {
                sqlx::query_as(
                    "SELECT payload_json, is_sample FROM runs WHERE id = $1 AND department_id = $2",
                )
                .bind(run_id)
                .bind(dept)
                .persistent(false).fetch_optional(&self.pool)
                .await?
            }
            None => {
                sqlx::query_as("SELECT payload_json, is_sample FROM runs WHERE id = $1")
                    .bind(run_id)
                    .persistent(false).fetch_optional(&self.pool)
                    .await?
            }
        };

        match row {
            Some((sqlx::types::Json(val), is_sample)) => {
                let mut analyzed: AnalyzedRun = serde_json::from_value(val)?;
                crate::settle_sample_mark(&mut analyzed, is_sample);
                Ok(Some(analyzed))
            }
            None => Ok(None),
        }
    }

    async fn list_runs(&self, filter: &RunFilter) -> Result<Vec<RunSummary>, StoreError> {
        let limit = filter.limit.unwrap_or(50).clamp(1, 500) as i64;
        let offset = filter.offset.unwrap_or(0) as i64;

        let mut qb = QueryBuilder::<Postgres>::new(
            r#"
            SELECT
                r.id, r.department_id, r.user_id, r.host_id, r.agent_id,
                r.deployment_mode, r.agent_version, r.model,
                r.started_at, r.ended_at, r.duration_ms, r.run_status,
                r.verdict_status, r.severity, r.confidence, r.output_item_count,
                r.secrets_scrubbed, r.critic_invoked, r.failure_codes_json,
                r.operator_badge, r.operator_what_happened, r.is_sample,
                r.payload_json->'tier1'->'coverage' AS coverage_json,
                (SELECT COUNT(*) FROM run_feedback f WHERE f.run_id = r.id) AS feedback_count
            FROM runs r
            WHERE 1=1
            "#,
        );
        push_run_filters(&mut qb, filter);
        qb.push(" ORDER BY r.started_at DESC, r.id DESC LIMIT ")
            .push_bind(limit)
            .push(" OFFSET ")
            .push_bind(offset);

        let rows = qb.build().persistent(false).fetch_all(&self.pool).await?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            out.push(pg_row_to_run_summary(&row)?);
        }
        Ok(out)
    }

    async fn count_runs(&self, filter: &RunFilter) -> Result<u64, StoreError> {
        let mut qb = QueryBuilder::<Postgres>::new("SELECT COUNT(*) FROM runs r WHERE 1=1");
        push_run_filters(&mut qb, filter);
        let count: i64 = qb.build_query_scalar().persistent(false).fetch_one(&self.pool).await?;
        Ok(count.max(0) as u64)
    }

    async fn get_baseline_samples(
        &self,
        department_id: &str,
        agent_id: &str,
        limit: u32,
    ) -> Result<Vec<BaselineSample>, StoreError> {
        let limit = limit.clamp(1, 1000) as i64;
        let rows = sqlx::query(
            r#"
            SELECT output_item_count, tool_call_count, duration_ms, token_count
            FROM runs
            WHERE department_id = $1
              AND agent_id = $2
              AND verdict_status <> 'silent_failure'
              AND is_sample = FALSE
            ORDER BY started_at DESC
            LIMIT $3
            "#,
        )
        .bind(department_id)
        .bind(agent_id)
        .bind(limit)
        .persistent(false).fetch_all(&self.pool)
        .await?;

        let mut samples = Vec::with_capacity(rows.len());
        for row in rows {
            let output_item_count: Option<i64> = row.try_get("output_item_count")?;
            let tool_call_count: i64 = row.try_get("tool_call_count")?;
            let duration_ms: i64 = row.try_get("duration_ms")?;
            let token_count: Option<i64> = row.try_get("token_count")?;
            samples.push(BaselineSample {
                output_item_count: output_item_count.map(|v| v.max(0) as u64),
                tool_call_count: tool_call_count.max(0) as u64,
                duration_ms: duration_ms.max(0),
                token_count: token_count.map(|v| v.max(0) as u64),
            });
        }
        Ok(samples)
    }

    async fn save_contract(&self, contract: &MissionContract) -> Result<(), StoreError> {
        let val = serde_json::to_value(contract)?;
        sqlx::query(
            r#"
            INSERT INTO mission_contracts (
                department_id, agent_id, risk_tier, data_classification, contract_json, updated_at
            )
            VALUES ($1, $2, $3, $4, $5, NOW())
            ON CONFLICT (department_id, agent_id) DO UPDATE SET
                risk_tier = EXCLUDED.risk_tier,
                data_classification = EXCLUDED.data_classification,
                contract_json = EXCLUDED.contract_json,
                updated_at = NOW()
            "#,
        )
        .bind(&contract.department)
        .bind(&contract.agent_id)
        .bind(risk_tier_to_str(contract.risk_tier))
        .bind(data_classification_to_str(contract.data_classification))
        .bind(sqlx::types::Json(val))
        .persistent(false).execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn save_contract_if_unchanged(
        &self,
        contract: &MissionContract,
        expected: Option<&MissionContract>,
    ) -> Result<bool, StoreError> {
        let val = serde_json::to_value(contract)?;
        let mut tx = self.pool.begin().await?;

        // The row is locked while it is compared and replaced. When there is no row, the
        // insert itself is the check: it writes nothing if another save got there first.
        let stored: Option<sqlx::types::Json<Value>> = sqlx::query_scalar(
            "SELECT contract_json FROM mission_contracts WHERE department_id = $1 AND agent_id = $2 FOR UPDATE",
        )
        .bind(&contract.department)
        .bind(&contract.agent_id)
        .persistent(false)
        .fetch_optional(&mut *tx)
        .await?;
        let had_row = stored.is_some();
        let stored: Option<MissionContract> = match stored {
            Some(sqlx::types::Json(val)) => Some(serde_json::from_value(val)?),
            None => None,
        };
        if !crate::same_contract(stored.as_ref(), expected) {
            return Ok(false);
        }

        let written = if had_row {
            sqlx::query(
                r#"
                UPDATE mission_contracts SET
                    risk_tier = $3,
                    data_classification = $4,
                    contract_json = $5,
                    updated_at = NOW()
                WHERE department_id = $1 AND agent_id = $2
                "#,
            )
        } else {
            sqlx::query(
                r#"
                INSERT INTO mission_contracts (
                    department_id, agent_id, risk_tier, data_classification, contract_json, updated_at
                )
                VALUES ($1, $2, $3, $4, $5, NOW())
                ON CONFLICT (department_id, agent_id) DO NOTHING
                "#,
            )
        }
        .bind(&contract.department)
        .bind(&contract.agent_id)
        .bind(risk_tier_to_str(contract.risk_tier))
        .bind(data_classification_to_str(contract.data_classification))
        .bind(sqlx::types::Json(val))
        .persistent(false)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if written != 1 {
            return Ok(false);
        }
        tx.commit().await?;
        Ok(true)
    }

    async fn get_contract(
        &self,
        department_id: &str,
        agent_id: &str,
    ) -> Result<Option<MissionContract>, StoreError> {
        let row: Option<sqlx::types::Json<Value>> = sqlx::query_scalar(
            "SELECT contract_json FROM mission_contracts WHERE department_id = $1 AND agent_id = $2",
        )
        .bind(department_id)
        .bind(agent_id)
        .persistent(false).fetch_optional(&self.pool)
        .await?;

        match row {
            Some(sqlx::types::Json(val)) => Ok(Some(serde_json::from_value(val)?)),
            None => Ok(None),
        }
    }

    async fn delete_contract(
        &self,
        department_id: &str,
        agent_id: &str,
    ) -> Result<Option<MissionContract>, StoreError> {
        let removed: Option<sqlx::types::Json<Value>> = sqlx::query_scalar(
            "DELETE FROM mission_contracts WHERE department_id = $1 AND agent_id = $2 RETURNING contract_json",
        )
        .bind(department_id)
        .bind(agent_id)
        .persistent(false).fetch_optional(&self.pool)
        .await?;

        match removed {
            Some(sqlx::types::Json(val)) => Ok(Some(serde_json::from_value(val)?)),
            None => Ok(None),
        }
    }

    async fn list_contracts(
        &self,
        department_scope: Option<&str>,
    ) -> Result<Vec<MissionContract>, StoreError> {
        let rows: Vec<sqlx::types::Json<Value>> = match department_scope {
            Some(dept) => {
                sqlx::query_scalar(
                    "SELECT contract_json FROM mission_contracts WHERE department_id = $1 ORDER BY agent_id ASC",
                )
                .bind(dept)
                .persistent(false).fetch_all(&self.pool)
                .await?
            }
            None => {
                sqlx::query_scalar(
                    "SELECT contract_json FROM mission_contracts ORDER BY department_id ASC, agent_id ASC",
                )
                .persistent(false).fetch_all(&self.pool)
                .await?
            }
        };

        let mut out = Vec::with_capacity(rows.len());
        for sqlx::types::Json(val) in rows {
            out.push(serde_json::from_value(val)?);
        }
        Ok(out)
    }

    async fn add_feedback(
        &self,
        feedback: &RunFeedback,
        department_scope: Option<&str>,
    ) -> Result<(), StoreError> {
        let run_dept: Option<String> = match department_scope {
            Some(dept) => {
                sqlx::query_scalar("SELECT department_id FROM runs WHERE id = $1 AND department_id = $2")
                    .bind(feedback.run_id)
                    .bind(dept)
                    .persistent(false).fetch_optional(&self.pool)
                    .await?
            }
            None => {
                sqlx::query_scalar("SELECT department_id FROM runs WHERE id = $1")
                    .bind(feedback.run_id)
                    .persistent(false).fetch_optional(&self.pool)
                    .await?
            }
        };

        let dept = run_dept
            .ok_or_else(|| StoreError::NotFound(format!("run '{}' not found", feedback.run_id)))?;

        sqlx::query(
            r#"
            INSERT INTO run_feedback (run_id, department_id, kind, note, actor, created_at)
            VALUES ($1, $2, $3, $4, $5, $6)
            "#,
        )
        .bind(feedback.run_id)
        .bind(&dept)
        .bind(feedback_kind_to_str(&feedback.kind))
        .bind(feedback.note.as_deref())
        .bind(&feedback.actor)
        .bind(feedback.created_at)
        .persistent(false).execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn list_feedback(
        &self,
        run_id: Uuid,
        department_scope: Option<&str>,
    ) -> Result<Vec<RunFeedback>, StoreError> {
        let rows = match department_scope {
            Some(dept) => {
                sqlx::query(
                    r#"
                    SELECT run_id, kind, note, actor, created_at
                    FROM run_feedback
                    WHERE run_id = $1 AND department_id = $2
                    ORDER BY created_at ASC, id ASC
                    "#,
                )
                .bind(run_id)
                .bind(dept)
                .persistent(false).fetch_all(&self.pool)
                .await?
            }
            None => {
                sqlx::query(
                    r#"
                    SELECT run_id, kind, note, actor, created_at
                    FROM run_feedback
                    WHERE run_id = $1
                    ORDER BY created_at ASC, id ASC
                    "#,
                )
                .bind(run_id)
                .persistent(false).fetch_all(&self.pool)
                .await?
            }
        };

        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            out.push(RunFeedback {
                run_id: row.try_get("run_id")?,
                kind: feedback_kind_from_str(&row.try_get::<String, _>("kind")?)?,
                note: row.try_get("note")?,
                actor: row.try_get("actor")?,
                created_at: row.try_get("created_at")?,
            });
        }
        Ok(out)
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
                    WHERE f.kind = 'escalate_to_engineering' AND r.department_id = $1
                    ORDER BY f.created_at DESC, f.id DESC
                    LIMIT $2
                    "#,
                )
                .bind(dept)
                .bind(limit)
                .persistent(false).fetch_all(&self.pool)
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
                    LIMIT $1
                    "#,
                )
                .bind(limit)
                .persistent(false).fetch_all(&self.pool)
                .await?
            }
        };

        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            out.push(EscalationRecord {
                run_id: row.try_get("run_id")?,
                note: row.try_get("note")?,
                actor: row.try_get("actor")?,
                created_at: row.try_get("created_at")?,
                department_id: row.try_get("department_id")?,
                agent_id: row.try_get("agent_id")?,
                user_id: row.try_get("user_id")?,
                verdict_status: verdict_status_from_str(
                    &row.try_get::<String, _>("verdict_status")?,
                )?,
            });
        }
        Ok(out)
    }

    async fn daily_run_counts(
        &self,
        since: DateTime<Utc>,
        department_scope: Option<&str>,
    ) -> Result<Vec<DailyRunCount>, StoreError> {
        let mut qb = QueryBuilder::<Postgres>::new(
            "SELECT to_char(started_at AT TIME ZONE 'UTC', 'YYYY-MM-DD') AS day, \
             department_id, agent_id, is_sample, \
             COUNT(*)::BIGINT AS runs, \
             COALESCE(SUM(CASE WHEN verdict_status <> 'healthy' THEN 1 ELSE 0 END), 0)::BIGINT AS flagged, \
             COALESCE(SUM(CASE WHEN verdict_status = 'healthy' \
                 AND payload_json->'tier1'->'coverage'->>'inspected' = '0' \
                 THEN 1 ELSE 0 END), 0)::BIGINT AS nothing_to_check \
             FROM runs WHERE started_at >= ",
        );
        qb.push_bind(since);
        if let Some(dept) = department_scope {
            qb.push(" AND department_id = ").push_bind(dept.to_string());
        }
        qb.push(" GROUP BY 1, 2, 3, 4 ORDER BY 1, 2, 3, 4");

        let rows = qb.build().persistent(false).fetch_all(&self.pool).await?;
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
                        department_id, agent_id, is_sample, host_id, deployment_mode,
                        verdict_status, secrets_scrubbed, output_item_count,
                        failure_codes_json, started_at,
                        (verdict_status = 'healthy'
                            AND payload_json->'tier1'->'coverage'->>'inspected' = '0')
                            IS TRUE AS nothing_to_check
                    FROM runs
                    WHERE department_id = $1
                    "#,
                )
                .bind(dept)
                .persistent(false).fetch_all(&self.pool)
                .await?
            }
            None => {
                sqlx::query(
                    r#"
                    SELECT
                        department_id, agent_id, is_sample, host_id, deployment_mode,
                        verdict_status, secrets_scrubbed, output_item_count,
                        failure_codes_json, started_at,
                        (verdict_status = 'healthy'
                            AND payload_json->'tier1'->'coverage'->>'inspected' = '0')
                            IS TRUE AS nothing_to_check
                    FROM runs
                    "#,
                )
                .persistent(false).fetch_all(&self.pool)
                .await?
            }
        };

        let mut total_runs = 0u64;
        let mut healthy_runs = 0u64;
        let mut nothing_to_check_runs = 0u64;
        let mut caveat_runs = 0u64;
        let mut silent_failure_runs = 0u64;
        let mut total_secrets_scrubbed = 0u64;
        let mut local_runs = 0u64;
        let mut cloud_runs = 0u64;
        let mut hub_synced_runs = 0u64;
        let mut unique_agents: HashSet<(String, String, bool)> = HashSet::new();
        let mut unique_hosts: HashSet<String> = HashSet::new();
        let mut code_counts: HashMap<FailureCode, u64> = HashMap::new();
        let mut agents_map: BTreeMap<(String, String, bool), AgentAcc> = BTreeMap::new();

        for row in rows {
            let dept: String = row.try_get("department_id")?;
            let agent: String = row.try_get("agent_id")?;
            let is_sample: bool = row.try_get("is_sample")?;
            let host: String = row.try_get("host_id")?;
            let mode = deployment_mode_from_str(&row.try_get::<String, _>("deployment_mode")?)?;
            let verdict = verdict_status_from_str(&row.try_get::<String, _>("verdict_status")?)?;
            let secrets = row.try_get::<i64, _>("secrets_scrubbed")?.max(0) as u64;
            let output_cnt: Option<i64> = row.try_get("output_item_count")?;
            let sqlx::types::Json(codes_val): sqlx::types::Json<Value> =
                row.try_get("failure_codes_json")?;
            let codes: Vec<FailureCode> = serde_json::from_value(codes_val).unwrap_or_default();
            let started_at: DateTime<Utc> = row.try_get("started_at")?;
            // A clean run with coverage recorded and no outside tool result checked.
            let nothing_to_check: bool = row.try_get("nothing_to_check")?;

            total_runs += 1;
            total_secrets_scrubbed = total_secrets_scrubbed.saturating_add(secrets);
            unique_agents.insert((dept.clone(), agent.clone(), is_sample));
            unique_hosts.insert(host.clone());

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
            for c in codes {
                *code_counts.entry(c).or_insert(0) += 1;
            }

            let acc = agents_map
                .entry((dept, agent, is_sample))
                .or_insert_with(|| AgentAcc::new(started_at));
            acc.total_runs += 1;
            acc.secrets_scrubbed = acc.secrets_scrubbed.saturating_add(secrets);
            acc.hosts.insert(host);
            match mode {
                DeploymentMode::Local => acc.seen_local = true,
                DeploymentMode::Cloud => acc.seen_cloud = true,
                DeploymentMode::HubSynced => acc.seen_hub_synced = true,
            }
            match verdict {
                VerdictStatus::Healthy => acc.healthy_runs += 1,
                VerdictStatus::Caveat => acc.caveat_runs += 1,
                VerdictStatus::SilentFailure => acc.silent_failure_runs += 1,
            }
            if nothing_to_check {
                acc.nothing_to_check_runs += 1;
            }
            if let Some(c) = output_cnt {
                acc.output_sum += c.max(0) as f64;
                acc.output_samples += 1;
            }
            if started_at > acc.last_seen_at {
                acc.last_seen_at = started_at;
            }
        }

        let mut top_failure_codes: Vec<FailureCodeCount> = code_counts
            .into_iter()
            .map(|(code, count)| FailureCodeCount { code, count })
            .collect();
        top_failure_codes.sort_by(|a, b| {
            b.count
                .cmp(&a.count)
                .then_with(|| a.code.as_str().cmp(b.code.as_str()))
        });

        let agents = agents_map
            .into_iter()
            .map(|((department_id, agent_id, sample), acc)| {
                let mut modes = Vec::new();
                if acc.seen_local {
                    modes.push(DeploymentMode::Local);
                }
                if acc.seen_cloud {
                    modes.push(DeploymentMode::Cloud);
                }
                if acc.seen_hub_synced {
                    modes.push(DeploymentMode::HubSynced);
                }
                AgentFleetSummary {
                    agent_id,
                    department_id,
                    sample,
                    deployment_modes: modes,
                    hosts: acc.hosts.into_iter().collect(),
                    total_runs: acc.total_runs,
                    healthy_runs: acc.healthy_runs,
                    verified_runs: acc.healthy_runs - acc.nothing_to_check_runs,
                    nothing_to_check_runs: acc.nothing_to_check_runs,
                    caveat_runs: acc.caveat_runs,
                    silent_failure_runs: acc.silent_failure_runs,
                    secrets_scrubbed: acc.secrets_scrubbed,
                    avg_output_count: (acc.output_samples > 0)
                        .then_some(acc.output_sum / acc.output_samples as f64),
                    last_seen_at: acc.last_seen_at,
                }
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
            unique_agents: unique_agents.len() as u64,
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
        let created_at = Utc::now();
        let val = serde_json::to_value(bundle)?;
        let payload_json = serde_json::to_string(bundle)?;
        let dept = &bundle.analyzed.run.identity.department_id;

        sqlx::query(
            r#"
            INSERT INTO sync_outbox (id, run_id, department_id, payload_json, attempts, created_at)
            VALUES ($1, $2, $3, $4, 0, $5)
            "#,
        )
        .bind(id)
        .bind(run_id)
        .bind(dept)
        .bind(sqlx::types::Json(val))
        .bind(created_at)
        .persistent(false).execute(&self.pool)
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
        let limit = limit.clamp(1, 500) as i64;
        let rows = sqlx::query(
            r#"
            SELECT id, run_id, payload_json, attempts, last_error, created_at, synced_at
            FROM sync_outbox
            WHERE synced_at IS NULL
            ORDER BY created_at ASC
            LIMIT $1
            "#,
        )
        .bind(limit)
        .persistent(false).fetch_all(&self.pool)
        .await?;

        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let sqlx::types::Json(val): sqlx::types::Json<Value> = row.try_get("payload_json")?;
            out.push(OutboxItem {
                id: row.try_get("id")?,
                run_id: row.try_get("run_id")?,
                payload_json: serde_json::to_string(&val)?,
                attempts: row.try_get::<i32, _>("attempts")?.max(0) as u32,
                last_error: row.try_get("last_error")?,
                created_at: row.try_get("created_at")?,
                synced_at: row.try_get("synced_at")?,
            });
        }
        Ok(out)
    }

    async fn rewrite_run_payload(&self, analyzed: &AnalyzedRun) -> Result<bool, StoreError> {
        let res = sqlx::query("UPDATE runs SET payload_json = $2 WHERE id = $1")
            .bind(analyzed.run.id)
            .bind(sqlx::types::Json(serde_json::to_value(analyzed)?))
            .persistent(false).execute(&self.pool)
            .await?;
        Ok(res.rows_affected() > 0)
    }

    async fn list_outbox_page(&self, offset: u32, limit: u32) -> Result<Vec<OutboxItem>, StoreError> {
        let rows = sqlx::query(
            r#"
            SELECT id, run_id, payload_json, attempts, last_error, created_at, synced_at
            FROM sync_outbox
            ORDER BY created_at ASC, id ASC
            LIMIT $1 OFFSET $2
            "#,
        )
        .bind(i64::from(limit))
        .bind(i64::from(offset))
        .persistent(false).fetch_all(&self.pool)
        .await?;

        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let sqlx::types::Json(val): sqlx::types::Json<Value> = row.try_get("payload_json")?;
            out.push(OutboxItem {
                id: row.try_get("id")?,
                run_id: row.try_get("run_id")?,
                payload_json: serde_json::to_string(&val)?,
                attempts: row.try_get::<i32, _>("attempts")?.max(0) as u32,
                last_error: row.try_get("last_error")?,
                created_at: row.try_get("created_at")?,
                synced_at: row.try_get("synced_at")?,
            });
        }
        Ok(out)
    }

    async fn rewrite_outbox_payload(&self, id: Uuid, payload_json: &str) -> Result<bool, StoreError> {
        let value: Value = serde_json::from_str(payload_json)?;
        let res = sqlx::query("UPDATE sync_outbox SET payload_json = $2 WHERE id = $1")
            .bind(id)
            .bind(sqlx::types::Json(value))
            .persistent(false).execute(&self.pool)
            .await?;
        Ok(res.rows_affected() > 0)
    }

    async fn compact(&self) -> Result<(), StoreError> {
        // Postgres reclaims the space of old row versions by itself.
        Ok(())
    }

    async fn mark_outbox_synced(&self, id: Uuid) -> Result<(), StoreError> {
        sqlx::query("UPDATE sync_outbox SET synced_at = NOW(), last_error = NULL WHERE id = $1")
            .bind(id)
            .persistent(false).execute(&self.pool)
            .await?;
        Ok(())
    }

    async fn record_outbox_failure(&self, id: Uuid, err: &str) -> Result<(), StoreError> {
        sqlx::query(
            "UPDATE sync_outbox SET attempts = attempts + 1, last_error = $2 WHERE id = $1",
        )
        .bind(id)
        .bind(err)
        .persistent(false).execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn append_audit_event(
        &self,
        actor: &str,
        department_id: Option<&str>,
        action: &str,
        resource_type: &str,
        resource_id: &str,
        details: Value,
    ) -> Result<AuditEvent, StoreError> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("SELECT pg_advisory_xact_lock($1)")
            .bind(AUDIT_ADVISORY_LOCK_KEY)
            .persistent(false).execute(&mut *tx)
            .await?;

        let prev: Option<(i64, String)> = sqlx::query_as(
            "SELECT seq, event_hash FROM audit_events ORDER BY seq DESC LIMIT 1",
        )
        .persistent(false).fetch_optional(&mut *tx)
        .await?;

        let prev_hash = prev
            .as_ref()
            .map(|(_, h)| h.clone())
            .unwrap_or_else(|| GENESIS_AUDIT_HASH.to_string());

        let id = Uuid::new_v4();
        let timestamp = Utc::now();
        let ts_str = timestamp.to_rfc3339_opts(SecondsFormat::Millis, true);
        let details_str = serde_json::to_string(&details)?;

        let event_hash = compute_audit_hash(
            &prev_hash,
            &id.to_string(),
            &ts_str,
            actor,
            department_id,
            action,
            resource_type,
            resource_id,
            &details_str,
        );

        let inserted_seq: i64 = sqlx::query_scalar(
            r#"
            INSERT INTO audit_events (
                id, timestamp, actor, department_id, action,
                resource_type, resource_id, details_json, prev_hash, event_hash
            )
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
            RETURNING seq
            "#,
        )
        .bind(id)
        .bind(timestamp)
        .bind(actor)
        .bind(department_id)
        .bind(action)
        .bind(resource_type)
        .bind(resource_id)
        .bind(sqlx::types::Json(&details))
        .bind(&prev_hash)
        .bind(&event_hash)
        .persistent(false).fetch_one(&mut *tx)
        .await?;

        tx.commit().await?;

        Ok(AuditEvent {
            id,
            seq: inserted_seq,
            timestamp,
            actor: actor.to_string(),
            department_id: department_id.map(str::to_string),
            action: action.to_string(),
            resource_type: resource_type.to_string(),
            resource_id: resource_id.to_string(),
            details,
            prev_hash,
            hash: event_hash,
        })
    }

    async fn list_audit_events(
        &self,
        department_scope: Option<&str>,
        limit: u32,
    ) -> Result<Vec<AuditEvent>, StoreError> {
        let limit = limit.clamp(1, 1000) as i64;
        let rows = match department_scope {
            Some(dept) => {
                sqlx::query(
                    r#"
                    SELECT seq, id, timestamp, actor, department_id, action,
                           resource_type, resource_id, details_json, prev_hash, event_hash
                    FROM audit_events
                    WHERE department_id = $1
                    ORDER BY seq DESC
                    LIMIT $2
                    "#,
                )
                .bind(dept)
                .bind(limit)
                .persistent(false).fetch_all(&self.pool)
                .await?
            }
            None => {
                sqlx::query(
                    r#"
                    SELECT seq, id, timestamp, actor, department_id, action,
                           resource_type, resource_id, details_json, prev_hash, event_hash
                    FROM audit_events
                    ORDER BY seq DESC
                    LIMIT $1
                    "#,
                )
                .bind(limit)
                .persistent(false).fetch_all(&self.pool)
                .await?
            }
        };

        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let sqlx::types::Json(details): sqlx::types::Json<Value> =
                row.try_get("details_json")?;
            out.push(AuditEvent {
                id: row.try_get("id")?,
                seq: row.try_get("seq")?,
                timestamp: row.try_get("timestamp")?,
                actor: row.try_get("actor")?,
                department_id: row.try_get("department_id")?,
                action: row.try_get("action")?,
                resource_type: row.try_get("resource_type")?,
                resource_id: row.try_get("resource_id")?,
                details,
                prev_hash: row.try_get("prev_hash")?,
                hash: row.try_get("event_hash")?,
            });
        }
        Ok(out)
    }

    async fn list_audit_events_by_action(
        &self,
        action: &str,
        department_scope: Option<&str>,
        limit: u32,
    ) -> Result<Vec<AuditEvent>, StoreError> {
        let limit = limit.clamp(1, 1000) as i64;
        let rows = match department_scope {
            Some(dept) => {
                sqlx::query(
                    r#"
                    SELECT seq, id, timestamp, actor, department_id, action,
                           resource_type, resource_id, details_json, prev_hash, event_hash
                    FROM audit_events
                    WHERE action = $1 AND department_id = $2
                    ORDER BY seq DESC
                    LIMIT $3
                    "#,
                )
                .bind(action)
                .bind(dept)
                .bind(limit)
                .persistent(false).fetch_all(&self.pool)
                .await?
            }
            None => {
                sqlx::query(
                    r#"
                    SELECT seq, id, timestamp, actor, department_id, action,
                           resource_type, resource_id, details_json, prev_hash, event_hash
                    FROM audit_events
                    WHERE action = $1
                    ORDER BY seq DESC
                    LIMIT $2
                    "#,
                )
                .bind(action)
                .bind(limit)
                .persistent(false).fetch_all(&self.pool)
                .await?
            }
        };

        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let sqlx::types::Json(details): sqlx::types::Json<Value> =
                row.try_get("details_json")?;
            out.push(AuditEvent {
                id: row.try_get("id")?,
                seq: row.try_get("seq")?,
                timestamp: row.try_get("timestamp")?,
                actor: row.try_get("actor")?,
                department_id: row.try_get("department_id")?,
                action: row.try_get("action")?,
                resource_type: row.try_get("resource_type")?,
                resource_id: row.try_get("resource_id")?,
                details,
                prev_hash: row.try_get("prev_hash")?,
                hash: row.try_get("event_hash")?,
            });
        }
        Ok(out)
    }

    async fn verify_audit_chain(&self) -> Result<bool, StoreError> {
        let rows = sqlx::query(
            r#"
            SELECT seq, id, timestamp, actor, department_id, action,
                   resource_type, resource_id, details_json, prev_hash, event_hash
            FROM audit_events
            ORDER BY seq ASC
            "#,
        )
        .persistent(false).fetch_all(&self.pool)
        .await?;

        let mut expected_prev = GENESIS_AUDIT_HASH.to_string();

        for (idx, row) in rows.into_iter().enumerate() {
            let expected_seq = (idx as i64) + 1;
            let seq: i64 = row.try_get("seq")?;
            if seq != expected_seq {
                return Ok(false);
            }
            let prev_hash: String = row.try_get("prev_hash")?;
            if prev_hash != expected_prev {
                return Ok(false);
            }
            let id: Uuid = row.try_get("id")?;
            let timestamp: DateTime<Utc> = row.try_get("timestamp")?;
            let actor: String = row.try_get("actor")?;
            let dept: Option<String> = row.try_get("department_id")?;
            let action: String = row.try_get("action")?;
            let resource_type: String = row.try_get("resource_type")?;
            let resource_id: String = row.try_get("resource_id")?;
            let sqlx::types::Json(details): sqlx::types::Json<Value> =
                row.try_get("details_json")?;
            let event_hash: String = row.try_get("event_hash")?;

            let ts_str = timestamp.to_rfc3339_opts(SecondsFormat::Millis, true);
            let details_str = serde_json::to_string(&details)?;
            let recomputed = compute_audit_hash(
                &prev_hash,
                &id.to_string(),
                &ts_str,
                &actor,
                dept.as_deref(),
                &action,
                &resource_type,
                &resource_id,
                &details_str,
            );
            if recomputed != event_hash {
                return Ok(false);
            }
            expected_prev = event_hash;
        }
        Ok(true)
    }

    async fn create_api_key(&self, record: &ApiKeyRecord) -> Result<(), StoreError> {
        let scopes_val = serde_json::to_value(&record.scopes)?;
        sqlx::query(
            r#"
            INSERT INTO api_keys (id, name, key_hash, department_id, scopes_json, created_at, revoked_at)
            VALUES ($1, $2, $3, $4, $5, $6, $7)
            "#,
        )
        .bind(record.id)
        .bind(&record.name)
        .bind(&record.key_hash)
        .bind(record.department_id.as_deref())
        .bind(sqlx::types::Json(scopes_val))
        .bind(record.created_at)
        .bind(record.revoked_at)
        .persistent(false).execute(&self.pool)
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
            WHERE key_hash = $1 AND revoked_at IS NULL
            "#,
        )
        .bind(key_hash)
        .persistent(false).fetch_optional(&self.pool)
        .await?;

        match row {
            Some(r) => Ok(Some(pg_row_to_api_key(&r)?)),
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
                    WHERE department_id = $1
                    ORDER BY created_at DESC
                    "#,
                )
                .bind(dept)
                .persistent(false).fetch_all(&self.pool)
                .await?
            }
            None => {
                sqlx::query(
                    r#"
                    SELECT id, name, key_hash, department_id, scopes_json, created_at, revoked_at
                    FROM api_keys
                    ORDER BY created_at DESC
                    "#,
                )
                .persistent(false).fetch_all(&self.pool)
                .await?
            }
        };

        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            out.push(pg_row_to_api_key(&r)?);
        }
        Ok(out)
    }

    async fn revoke_api_key(&self, id: Uuid) -> Result<(), StoreError> {
        sqlx::query("UPDATE api_keys SET revoked_at = NOW() WHERE id = $1 AND revoked_at IS NULL")
            .bind(id)
            .persistent(false).execute(&self.pool)
            .await?;
        Ok(())
    }

    async fn record_issue(
        &self,
        fingerprint: &str,
        offending_tool: &str,
        analyzed: &AnalyzedRun,
    ) -> Result<IssueRecordOutcome, StoreError> {
        let mut tx = self.pool.begin().await?;
        let existing = sqlx::query(
            r#"
            SELECT
                occurrence_count, highest_severity, latest_status, status,
                last_seen, affected_users_json, affected_hosts_json,
                latest_run_id, operator_summary
            FROM tracked_issues
            WHERE fingerprint = $1
            FOR UPDATE
            "#,
        )
        .bind(fingerprint)
        .persistent(false).fetch_optional(&mut *tx)
        .await?;

        let now = analyzed.run.ended_at;
        let severity = analyzed.report.engineering.severity;
        let status = analyzed.report.status;
        let primary_code_str = analyzed
            .report
            .engineering
            .failure_codes
            .first()
            .map(|c| c.as_str().to_string());

        let outcome = match existing {
            None => {
                let users = serde_json::to_value(vec![&analyzed.run.identity.user_id])?;
                let hosts = serde_json::to_value(vec![&analyzed.run.identity.host_id])?;
                sqlx::query(
                    r#"
                    INSERT INTO tracked_issues (
                        fingerprint, department_id, agent_id, primary_failure_code, offending_tool,
                        occurrence_count, highest_severity, latest_status, status,
                        first_seen, last_seen, affected_users_json, affected_hosts_json,
                        latest_run_id, operator_summary
                    )
                    VALUES ($1, $2, $3, $4, $5, 1, $6, $7, 'open', $8, $8, $9, $10, $11, $12)
                    "#,
                )
                .bind(fingerprint)
                .bind(&analyzed.run.identity.department_id)
                .bind(&analyzed.run.identity.agent_id)
                .bind(primary_code_str.as_deref())
                .bind(offending_tool)
                .bind(severity_to_str(severity))
                .bind(verdict_status_to_str(status))
                .bind(now)
                .bind(sqlx::types::Json(users))
                .bind(sqlx::types::Json(hosts))
                .bind(analyzed.run.id)
                .bind(&analyzed.report.operator.what_happened)
                .persistent(false).execute(&mut *tx)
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
                let prev_status =
                    verdict_status_from_str(&row.try_get::<String, _>("latest_status")?)?;
                let prev_lifecycle = issue_status_from_str(&row.try_get::<String, _>("status")?)?;
                let prev_last_seen: DateTime<Utc> = row.try_get("last_seen")?;
                let prev_run_id: Uuid = row.try_get("latest_run_id")?;
                let prev_summary: String = row.try_get("operator_summary")?;
                let sqlx::types::Json(users_val): sqlx::types::Json<Value> =
                    row.try_get("affected_users_json")?;
                let sqlx::types::Json(hosts_val): sqlx::types::Json<Value> =
                    row.try_get("affected_hosts_json")?;

                let mut users: BTreeSet<String> = serde_json::from_value::<Vec<String>>(users_val)
                    .unwrap_or_default()
                    .into_iter()
                    .collect();
                users.insert(analyzed.run.identity.user_id.clone());

                let mut hosts: BTreeSet<String> = serde_json::from_value::<Vec<String>>(hosts_val)
                    .unwrap_or_default()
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
                            now,
                            status,
                            analyzed.run.id,
                            analyzed.report.operator.what_happened.clone(),
                        )
                    } else {
                        (prev_last_seen, prev_status, prev_run_id, prev_summary)
                    };

                sqlx::query(
                    r#"
                    UPDATE tracked_issues
                    SET occurrence_count = $1,
                        highest_severity = $2,
                        latest_status = $3,
                        status = $4,
                        resolved_at = CASE WHEN $5 THEN NULL ELSE resolved_at END,
                        last_seen = $6,
                        affected_users_json = $7,
                        affected_hosts_json = $8,
                        latest_run_id = $9,
                        operator_summary = $10
                    WHERE fingerprint = $11
                    "#,
                )
                .bind(new_count)
                .bind(severity_to_str(highest_sev))
                .bind(verdict_status_to_str(next_status))
                .bind(next_lifecycle.as_str())
                .bind(regressed)
                .bind(next_last_seen)
                .bind(sqlx::types::Json(serde_json::to_value(
                    users.into_iter().collect::<Vec<_>>(),
                )?))
                .bind(sqlx::types::Json(serde_json::to_value(
                    hosts.into_iter().collect::<Vec<_>>(),
                )?))
                .bind(next_run_id)
                .bind(&next_summary)
                .bind(fingerprint)
                .persistent(false).execute(&mut *tx)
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
            WHERE fingerprint = $1
            "#,
        )
        .bind(fingerprint)
        .persistent(false).fetch_optional(&self.pool)
        .await?;

        match row {
            Some(r) => Ok(Some(pg_row_to_tracked_issue(&r)?)),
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
                    WHERE department_id = $1
                    ORDER BY last_seen DESC
                    "#,
                )
                .bind(dept)
                .persistent(false).fetch_all(&self.pool)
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
                .persistent(false).fetch_all(&self.pool)
                .await?
            }
        };

        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            out.push(pg_row_to_tracked_issue(&r)?);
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
        let resolved_at = (status == IssueStatus::Resolved).then(Utc::now);
        sqlx::query(
            r#"
            UPDATE tracked_issues
            SET status = $1,
                resolution_note = COALESCE($2, resolution_note),
                resolved_at = $3
            WHERE fingerprint = $4
            "#,
        )
        .bind(status.as_str())
        .bind(resolution_note)
        .bind(resolved_at)
        .bind(fingerprint)
        .persistent(false).execute(&self.pool)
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
            SET triage_classification = $1,
                triage_note = $2,
                draft_pr_url = COALESCE($3, draft_pr_url)
            WHERE fingerprint = $4
            "#,
        )
        .bind(classification.as_str())
        .bind(note)
        .bind(draft_pr_url.filter(|s| !s.trim().is_empty()))
        .bind(fingerprint)
        .persistent(false).execute(&self.pool)
        .await?;

        self.get_issue(fingerprint).await
    }

    async fn add_suppression_rule(&self, rule: &SuppressionRule) -> Result<(), StoreError> {
        let code_str = rule.failure_code.as_str();
        let exists: i64 = sqlx::query_scalar(
            r#"
            SELECT COUNT(*) FROM suppression_rules
            WHERE department_id = $1 AND agent_id = $2 AND failure_code = $3
              AND COALESCE(tool_name, '') = COALESCE($4, '')
            "#,
        )
        .bind(&rule.department_id)
        .bind(&rule.agent_id)
        .bind(code_str)
        .bind(rule.tool_name.as_deref())
        .persistent(false).fetch_one(&self.pool)
        .await?;

        if exists > 0 {
            return Ok(());
        }

        sqlx::query(
            r#"
            INSERT INTO suppression_rules (
                id, department_id, agent_id, failure_code, tool_name, reason, created_by, created_at
            )
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
            "#,
        )
        .bind(rule.id)
        .bind(&rule.department_id)
        .bind(&rule.agent_id)
        .bind(code_str)
        .bind(rule.tool_name.as_deref())
        .bind(&rule.reason)
        .bind(&rule.created_by)
        .bind(rule.created_at)
        .persistent(false).execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn list_suppression_rules(
        &self,
        department_scope: Option<&str>,
        agent_id: Option<&str>,
    ) -> Result<Vec<SuppressionRule>, StoreError> {
        let mut qb = QueryBuilder::<Postgres>::new(
            "SELECT id, department_id, agent_id, failure_code, tool_name, reason, created_by, created_at FROM suppression_rules WHERE 1=1",
        );
        if let Some(dept) = department_scope {
            qb.push(" AND department_id = ").push_bind(dept);
        }
        if let Some(agent) = agent_id {
            qb.push(" AND agent_id = ").push_bind(agent);
        }
        qb.push(" ORDER BY created_at DESC");

        let rows = qb.build().persistent(false).fetch_all(&self.pool).await?;
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            let code_str: String = r.try_get("failure_code")?;
            let failure_code: FailureCode = serde_json::from_str(&format!("\"{code_str}\""))
                .map_err(|e| StoreError::InvalidInput(format!("invalid failure_code: {e}")))?;
            out.push(SuppressionRule {
                id: r.try_get("id")?,
                department_id: r.try_get("department_id")?,
                agent_id: r.try_get("agent_id")?,
                failure_code,
                tool_name: r.try_get("tool_name")?,
                reason: r.try_get("reason")?,
                created_by: r.try_get("created_by")?,
                created_at: r.try_get("created_at")?,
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
                sqlx::query("DELETE FROM suppression_rules WHERE id = $1 AND department_id = $2")
                    .bind(id)
                    .bind(dept)
                    .persistent(false).execute(&self.pool)
                    .await?
                    .rows_affected()
            }
            None => sqlx::query("DELETE FROM suppression_rules WHERE id = $1")
                .bind(id)
                .persistent(false).execute(&self.pool)
                .await?
                .rows_affected(),
        };
        Ok(affected > 0)
    }

    async fn storage_stats(&self) -> Result<StorageStats, StoreError> {
        let row = sqlx::query(
            r#"
            SELECT
                pg_database_size(current_database()) AS db_size_bytes,
                (SELECT COUNT(*) FROM runs) AS run_count,
                (SELECT COUNT(*) FROM sync_outbox WHERE synced_at IS NULL) AS pending_outbox_count,
                (SELECT COUNT(*) FROM audit_events) AS audit_event_count
            "#,
        )
        .persistent(false)
        .fetch_one(&self.pool)
        .await?;

        let db_size: i64 = row.try_get("db_size_bytes").unwrap_or(0);
        let run_count: i64 = row.try_get("run_count")?;
        let pending_outbox_count: i64 = row.try_get("pending_outbox_count")?;
        let audit_event_count: i64 = row.try_get("audit_event_count")?;

        Ok(StorageStats {
            db_size_bytes: db_size.max(0) as u64,
            run_count: run_count.max(0) as u64,
            pending_outbox_count: pending_outbox_count.max(0) as u64,
            audit_event_count: audit_event_count.max(0) as u64,
            journal_mode: "postgresql".to_string(),
        })
    }

    async fn prune_retention(
        &self,
        max_age_days: Option<u32>,
        _max_db_bytes: Option<u64>,
    ) -> Result<PruneReport, StoreError> {
        let mut report = PruneReport::default();
        if let Some(days) = max_age_days.filter(|&d| d > 0) {
            let cutoff = Utc::now() - chrono::Duration::days(i64::from(days));
            let deleted_runs = sqlx::query("DELETE FROM runs WHERE started_at < $1")
                .bind(cutoff)
                .persistent(false).execute(&self.pool)
                .await?
                .rows_affected();
            let deleted_outbox = sqlx::query(
                "DELETE FROM sync_outbox WHERE synced_at IS NOT NULL AND synced_at < $1",
            )
            .bind(cutoff)
            .persistent(false).execute(&self.pool)
            .await?
            .rows_affected();
            report.runs_pruned_by_age = deleted_runs;
            report.synced_outbox_pruned = deleted_outbox;
        }
        report.db_size_bytes_after = self.storage_stats().await?.db_size_bytes;
        Ok(report)
    }

    async fn delete_sample_runs(&self) -> Result<fm_core::SampleRunsRemoved, StoreError> {
        // The issues first, while the runs that opened them can still be found. A sample's
        // issue is never shared with a real run, so the issue's latest run says whose it is.
        let issues = sqlx::query(
            "DELETE FROM tracked_issues WHERE latest_run_id IN (SELECT id FROM runs WHERE is_sample)",
        )
        .persistent(false).execute(&self.pool)
        .await?
        .rows_affected();
        // Notes on a run go with it: `run_feedback` rows are deleted by the foreign key.
        let runs = sqlx::query("DELETE FROM runs WHERE is_sample")
            .persistent(false).execute(&self.pool)
            .await?
            .rows_affected();
        Ok(fm_core::SampleRunsRemoved { runs, issues })
    }

    async fn count_sample_runs(&self) -> Result<u64, StoreError> {
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM runs WHERE is_sample")
            .persistent(false).fetch_one(&self.pool)
            .await?;
        Ok(count.max(0) as u64)
    }

    async fn get_integration_settings(&self) -> Result<IntegrationSettings, StoreError> {
        let row: Option<sqlx::types::Json<Value>> = sqlx::query_scalar(
            "SELECT settings_json FROM integration_settings WHERE singleton_id = 1",
        )
        .persistent(false).fetch_optional(&self.pool)
        .await?;

        match row {
            Some(sqlx::types::Json(val)) => Ok(serde_json::from_value(val)?),
            None => Ok(IntegrationSettings::default()),
        }
    }

    async fn save_integration_settings(
        &self,
        settings: &IntegrationSettings,
    ) -> Result<(), StoreError> {
        let val = serde_json::to_value(settings)?;
        sqlx::query(
            r#"
            INSERT INTO integration_settings (singleton_id, settings_json, updated_at)
            VALUES (1, $1, NOW())
            ON CONFLICT (singleton_id) DO UPDATE SET
                settings_json = EXCLUDED.settings_json,
                updated_at = NOW()
            "#,
        )
        .bind(sqlx::types::Json(val))
        .persistent(false).execute(&self.pool)
        .await?;
        Ok(())
    }
}

fn push_run_filters(qb: &mut QueryBuilder<Postgres>, filter: &RunFilter) {
    if let Some(ref dept) = filter.department_id {
        qb.push(" AND r.department_id = ").push_bind(dept);
    }
    if let Some(ref agent) = filter.agent_id {
        qb.push(" AND r.agent_id = ").push_bind(agent);
    }
    if let Some(ref user) = filter.user_id {
        qb.push(" AND r.user_id = ").push_bind(user);
    }
    if let Some(ref host) = filter.host_id {
        qb.push(" AND r.host_id = ").push_bind(host);
    }
    if let Some(mode) = filter.deployment_mode {
        qb.push(" AND r.deployment_mode = ")
            .push_bind(deployment_mode_to_str(mode));
    }
    if let Some(verdict) = filter.status {
        qb.push(" AND r.verdict_status = ")
            .push_bind(verdict_status_to_str(verdict));
    }
}

fn pg_row_to_run_summary(row: &PgRow) -> Result<RunSummary, StoreError> {
    let sqlx::types::Json(codes_val): sqlx::types::Json<Value> =
        row.try_get("failure_codes_json")?;
    let failure_codes: Vec<FailureCode> = serde_json::from_value(codes_val).unwrap_or_default();
    let feedback_count: i64 = row.try_get("feedback_count")?;
    let sample: bool = row.try_get("is_sample")?;
    // Null on a run recorded before coverage was counted.
    let coverage_json: Option<sqlx::types::Json<Value>> = row.try_get("coverage_json")?;
    let coverage = coverage_json
        .and_then(|sqlx::types::Json(value)| serde_json::from_value::<RunCoverage>(value).ok());

    Ok(RunSummary {
        run_id: row.try_get("id")?,
        identity: RunIdentity {
            department_id: row.try_get("department_id")?,
            user_id: row.try_get("user_id")?,
            host_id: row.try_get("host_id")?,
            agent_id: row.try_get("agent_id")?,
            deployment_mode: deployment_mode_from_str(
                &row.try_get::<String, _>("deployment_mode")?,
            )?,
            agent_version: row.try_get("agent_version")?,
            model: row.try_get("model")?,
        },
        started_at: row.try_get("started_at")?,
        ended_at: row.try_get("ended_at")?,
        duration_ms: row.try_get("duration_ms")?,
        run_status: run_status_from_str(&row.try_get::<String, _>("run_status")?)?,
        verdict_status: verdict_status_from_str(&row.try_get::<String, _>("verdict_status")?)?,
        badge: row.try_get("operator_badge")?,
        operator_what_happened: {
            let what: String = row.try_get("operator_what_happened")?;
            if sample {
                what
            } else {
                fm_core::without_sample_label(&what).to_string()
            }
        },
        failure_codes,
        severity: severity_from_str(&row.try_get::<String, _>("severity")?)?,
        confidence: row.try_get("confidence")?,
        output_item_count: row
            .try_get::<Option<i64>, _>("output_item_count")?
            .map(|v| v.max(0) as u64),
        secrets_scrubbed: row.try_get::<i64, _>("secrets_scrubbed")?.max(0) as u32,
        has_critic: row.try_get("critic_invoked")?,
        feedback_count: feedback_count.max(0) as u32,
        coverage,
        sample,
    })
}

fn pg_row_to_api_key(row: &PgRow) -> Result<ApiKeyRecord, StoreError> {
    let sqlx::types::Json(scopes_val): sqlx::types::Json<Value> = row.try_get("scopes_json")?;
    let scopes: Vec<RoleScope> = serde_json::from_value(scopes_val)?;
    Ok(ApiKeyRecord {
        id: row.try_get("id")?,
        name: row.try_get("name")?,
        key_hash: row.try_get("key_hash")?,
        department_id: row.try_get("department_id")?,
        scopes,
        created_at: row.try_get("created_at")?,
        revoked_at: row.try_get("revoked_at")?,
    })
}

fn pg_row_to_tracked_issue(row: &PgRow) -> Result<TrackedIssue, StoreError> {
    let primary_code_opt: Option<String> = row.try_get("primary_failure_code")?;
    let primary_failure_code = primary_code_opt
        .and_then(|s| serde_json::from_str::<FailureCode>(&format!("\"{s}\"")).ok());
    let triage_classification = row
        .try_get::<Option<String>, _>("triage_classification")?
        .and_then(|s| serde_json::from_str::<TriageClassification>(&format!("\"{s}\"")).ok());
    let sqlx::types::Json(users_val): sqlx::types::Json<Value> =
        row.try_get("affected_users_json")?;
    let sqlx::types::Json(hosts_val): sqlx::types::Json<Value> =
        row.try_get("affected_hosts_json")?;

    Ok(TrackedIssue {
        fingerprint: row.try_get("fingerprint")?,
        department_id: row.try_get("department_id")?,
        agent_id: row.try_get("agent_id")?,
        primary_failure_code,
        offending_tool: row.try_get("offending_tool")?,
        occurrence_count: row.try_get::<i64, _>("occurrence_count")?.max(0) as u64,
        highest_severity: severity_from_str(&row.try_get::<String, _>("highest_severity")?)?,
        latest_status: verdict_status_from_str(&row.try_get::<String, _>("latest_status")?)?,
        status: issue_status_from_str(&row.try_get::<String, _>("status")?)?,
        resolution_note: row.try_get("resolution_note")?,
        resolved_at: row.try_get("resolved_at")?,
        triage_classification,
        triage_note: row.try_get("triage_note")?,
        draft_pr_url: row.try_get("draft_pr_url")?,
        first_seen: row.try_get("first_seen")?,
        last_seen: row.try_get("last_seen")?,
        affected_users: serde_json::from_value(users_val).unwrap_or_default(),
        affected_hosts: serde_json::from_value(hosts_val).unwrap_or_default(),
        latest_run_id: row.try_get("latest_run_id")?,
        operator_summary: row.try_get("operator_summary")?,
    })
}

struct AgentAcc {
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
    output_sum: f64,
    output_samples: u64,
    last_seen_at: DateTime<Utc>,
}

impl AgentAcc {
    fn new(ts: DateTime<Utc>) -> Self {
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
            output_sum: 0.0,
            output_samples: 0,
            last_seen_at: ts,
        }
    }
}

fn deployment_mode_to_str(m: DeploymentMode) -> &'static str {
    match m {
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
        other => Err(StoreError::InvalidInput(format!("unknown deployment_mode: {other}"))),
    }
}

fn run_status_to_str(s: RunStatus) -> &'static str {
    match s {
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
        other => Err(StoreError::InvalidInput(format!("unknown run_status: {other}"))),
    }
}

fn verdict_status_to_str(s: VerdictStatus) -> &'static str {
    match s {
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
        other => Err(StoreError::InvalidInput(format!("unknown verdict_status: {other}"))),
    }
}

fn severity_to_str(s: Severity) -> &'static str {
    match s {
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
        other => Err(StoreError::InvalidInput(format!("unknown severity: {other}"))),
    }
}

fn issue_status_from_str(s: &str) -> Result<IssueStatus, StoreError> {
    match s {
        "open" => Ok(IssueStatus::Open),
        "resolved" => Ok(IssueStatus::Resolved),
        "ignored" => Ok(IssueStatus::Ignored),
        other => Err(StoreError::InvalidInput(format!("unknown issue status: {other}"))),
    }
}

fn feedback_kind_to_str(k: &FeedbackKind) -> &'static str {
    match k {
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
        other => Err(StoreError::InvalidInput(format!("unknown feedback_kind: {other}"))),
    }
}

fn risk_tier_to_str(r: RiskTier) -> &'static str {
    match r {
        RiskTier::Low => "low",
        RiskTier::Medium => "medium",
        RiskTier::High => "high",
        RiskTier::Critical => "critical",
    }
}

fn data_classification_to_str(d: DataClassification) -> &'static str {
    match d {
        DataClassification::Standard => "standard",
        DataClassification::Restricted => "restricted",
        DataClassification::Critical => "critical",
    }
}
