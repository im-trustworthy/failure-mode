-- FailureMode SQLite persistence schema (behind the `fm_store::Store` trait).
-- Timestamps are stored as canonical UTC RFC3339 TEXT (fixed 9-digit nanos)
-- so lexicographical ordering matches chronological ordering in SQLite.

CREATE TABLE IF NOT EXISTS runs (
    id TEXT PRIMARY KEY,
    department_id TEXT NOT NULL,
    user_id TEXT NOT NULL,
    host_id TEXT NOT NULL,
    agent_id TEXT NOT NULL,
    deployment_mode TEXT NOT NULL,
    agent_version TEXT,
    model TEXT,
    started_at TEXT NOT NULL,
    ended_at TEXT NOT NULL,
    duration_ms BIGINT NOT NULL,
    run_status TEXT NOT NULL,
    verdict_status TEXT NOT NULL,
    severity TEXT NOT NULL,
    confidence DOUBLE PRECISION NOT NULL,
    badge TEXT NOT NULL,
    operator_what_happened TEXT NOT NULL,
    failure_codes_json TEXT NOT NULL,
    output_item_count BIGINT,
    tool_call_count BIGINT NOT NULL,
    token_count BIGINT,
    secrets_scrubbed INTEGER NOT NULL,
    has_critic BOOLEAN NOT NULL,
    analyzed_json TEXT NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    is_sample BOOLEAN NOT NULL DEFAULT 0
);

CREATE INDEX IF NOT EXISTS idx_runs_dept_started
    ON runs (department_id, started_at DESC);

CREATE INDEX IF NOT EXISTS idx_runs_dept_agent_started
    ON runs (department_id, agent_id, started_at DESC);

CREATE INDEX IF NOT EXISTS idx_runs_verdict_started
    ON runs (verdict_status, started_at DESC);

CREATE INDEX IF NOT EXISTS idx_runs_host
    ON runs (host_id);

CREATE INDEX IF NOT EXISTS idx_runs_user
    ON runs (user_id);

CREATE INDEX IF NOT EXISTS idx_runs_deployment_mode
    ON runs (deployment_mode);

CREATE TABLE IF NOT EXISTS mission_contracts (
    department_id TEXT NOT NULL,
    agent_id TEXT NOT NULL,
    mission TEXT NOT NULL,
    risk_tier TEXT NOT NULL,
    data_classification TEXT NOT NULL,
    contract_json TEXT NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (department_id, agent_id)
);

CREATE INDEX IF NOT EXISTS idx_mission_contracts_dept
    ON mission_contracts (department_id);

CREATE TABLE IF NOT EXISTS run_feedback (
    id TEXT PRIMARY KEY,
    run_id TEXT NOT NULL REFERENCES runs(id) ON DELETE CASCADE,
    kind TEXT NOT NULL,
    note TEXT,
    actor TEXT NOT NULL,
    created_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_run_feedback_run_id
    ON run_feedback (run_id, created_at ASC);

CREATE TABLE IF NOT EXISTS sync_outbox (
    id TEXT PRIMARY KEY,
    run_id TEXT NOT NULL,
    payload_json TEXT NOT NULL,
    attempts INTEGER NOT NULL DEFAULT 0,
    last_error TEXT,
    created_at TEXT NOT NULL,
    synced_at TEXT
);

CREATE INDEX IF NOT EXISTS idx_sync_outbox_pending
    ON sync_outbox (synced_at, created_at ASC);

CREATE INDEX IF NOT EXISTS idx_sync_outbox_run_id
    ON sync_outbox (run_id);

-- SQLite uses `INTEGER PRIMARY KEY AUTOINCREMENT`;
-- PostgreSQL equivalent: `seq BIGSERIAL PRIMARY KEY`.
CREATE TABLE IF NOT EXISTS audit_events (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    id TEXT NOT NULL UNIQUE,
    timestamp TEXT NOT NULL,
    actor TEXT NOT NULL,
    department_id TEXT,
    action TEXT NOT NULL,
    resource_type TEXT NOT NULL,
    resource_id TEXT NOT NULL,
    details_json TEXT NOT NULL,
    prev_hash TEXT NOT NULL,
    hash TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_audit_events_dept_seq
    ON audit_events (department_id, seq DESC);

CREATE INDEX IF NOT EXISTS idx_audit_events_resource
    ON audit_events (resource_type, resource_id);

CREATE TABLE IF NOT EXISTS api_keys (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    key_hash TEXT NOT NULL UNIQUE,
    department_id TEXT,
    scopes_json TEXT NOT NULL,
    created_at TEXT NOT NULL,
    revoked_at TEXT
);

CREATE INDEX IF NOT EXISTS idx_api_keys_hash
    ON api_keys (key_hash);

CREATE INDEX IF NOT EXISTS idx_api_keys_dept
    ON api_keys (department_id);

CREATE TABLE IF NOT EXISTS tracked_issues (
    fingerprint TEXT PRIMARY KEY,
    department_id TEXT NOT NULL,
    agent_id TEXT NOT NULL,
    primary_failure_code TEXT,
    offending_tool TEXT NOT NULL,
    occurrence_count INTEGER NOT NULL DEFAULT 1,
    highest_severity TEXT NOT NULL,
    latest_status TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'open',
    resolution_note TEXT,
    resolved_at TEXT,
    triage_classification TEXT,
    triage_note TEXT,
    draft_pr_url TEXT,
    first_seen TEXT NOT NULL,
    last_seen TEXT NOT NULL,
    affected_users_json TEXT NOT NULL,
    affected_hosts_json TEXT NOT NULL,
    latest_run_id TEXT NOT NULL,
    operator_summary TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_tracked_issues_dept
    ON tracked_issues (department_id, last_seen DESC);

CREATE TABLE IF NOT EXISTS suppression_rules (
    id TEXT PRIMARY KEY,
    department_id TEXT NOT NULL,
    agent_id TEXT NOT NULL,
    failure_code TEXT NOT NULL,
    tool_name TEXT,
    reason TEXT NOT NULL,
    created_by TEXT NOT NULL,
    created_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_suppression_rules_dept_agent
    ON suppression_rules (department_id, agent_id);

CREATE TABLE IF NOT EXISTS integration_settings (
    singleton_id INTEGER PRIMARY KEY CHECK (singleton_id = 1),
    settings_json TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
