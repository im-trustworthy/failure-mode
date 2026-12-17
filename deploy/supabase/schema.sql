-- FailureMode Supabase / PostgreSQL Schema (paste into Supabase SQL Editor, or let
-- `failuremode server --db postgresql://...` apply it automatically on startup).
--
-- Connection tips for Supabase:
--   1. Direct connection (port 5432) OR Transaction Pooler (port 6543, PgBouncer) are BOTH supported
--      (`PostgresStore` disables prepared-statement caching automatically for PgBouncer compatibility).
--   2. Set FAILUREMODE_DB="postgresql://postgres.<ref>:<password>@aws-0-<region>.pooler.supabase.com:6543/postgres?sslmode=require"
--   3. Row Level Security (RLS) is enabled with deny-by-default for PostgREST anon/authenticated roles.

CREATE TABLE IF NOT EXISTS runs (
    id UUID PRIMARY KEY,
    department_id TEXT NOT NULL,
    user_id TEXT NOT NULL,
    host_id TEXT NOT NULL,
    agent_id TEXT NOT NULL,
    deployment_mode TEXT NOT NULL,
    agent_version TEXT,
    model TEXT,
    started_at TIMESTAMPTZ NOT NULL,
    ended_at TIMESTAMPTZ NOT NULL,
    duration_ms BIGINT NOT NULL,
    run_status TEXT NOT NULL,
    verdict_status TEXT NOT NULL,
    severity TEXT NOT NULL,
    confidence DOUBLE PRECISION NOT NULL DEFAULT 1.0,
    output_item_count BIGINT,
    tool_call_count BIGINT NOT NULL DEFAULT 0,
    token_count BIGINT,
    secrets_scrubbed BIGINT NOT NULL DEFAULT 0,
    critic_invoked BOOLEAN NOT NULL DEFAULT FALSE,
    failure_codes_json JSONB NOT NULL DEFAULT '[]'::jsonb,
    operator_badge TEXT NOT NULL,
    operator_what_happened TEXT NOT NULL,
    payload_json JSONB NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX IF NOT EXISTS idx_runs_dept_started
    ON runs (department_id, started_at DESC);

CREATE INDEX IF NOT EXISTS idx_runs_dept_agent_started
    ON runs (department_id, agent_id, started_at DESC);

CREATE INDEX IF NOT EXISTS idx_runs_verdict_started
    ON runs (verdict_status, started_at DESC);

CREATE INDEX IF NOT EXISTS idx_runs_baseline_lookup
    ON runs (department_id, agent_id, started_at DESC)
    WHERE verdict_status <> 'silent_failure';

CREATE TABLE IF NOT EXISTS mission_contracts (
    department_id TEXT NOT NULL,
    agent_id TEXT NOT NULL,
    risk_tier TEXT NOT NULL,
    data_classification TEXT NOT NULL,
    contract_json JSONB NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (department_id, agent_id)
);

CREATE TABLE IF NOT EXISTS run_feedback (
    id BIGSERIAL PRIMARY KEY,
    run_id UUID NOT NULL REFERENCES runs(id) ON DELETE CASCADE,
    department_id TEXT NOT NULL,
    kind TEXT NOT NULL,
    note TEXT,
    actor TEXT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX IF NOT EXISTS idx_run_feedback_run
    ON run_feedback (run_id, created_at ASC);

CREATE TABLE IF NOT EXISTS sync_outbox (
    id UUID PRIMARY KEY,
    run_id UUID NOT NULL,
    department_id TEXT NOT NULL,
    payload_json JSONB NOT NULL,
    attempts INTEGER NOT NULL DEFAULT 0,
    last_error TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    synced_at TIMESTAMPTZ
);

CREATE INDEX IF NOT EXISTS idx_sync_outbox_pending
    ON sync_outbox (created_at ASC)
    WHERE synced_at IS NULL;

CREATE TABLE IF NOT EXISTS audit_events (
    seq BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    id UUID NOT NULL UNIQUE,
    timestamp TIMESTAMPTZ NOT NULL,
    actor TEXT NOT NULL,
    department_id TEXT,
    action TEXT NOT NULL,
    resource_type TEXT NOT NULL,
    resource_id TEXT NOT NULL,
    details_json JSONB NOT NULL DEFAULT '{}'::jsonb,
    prev_hash TEXT NOT NULL,
    event_hash TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_audit_dept_seq
    ON audit_events (department_id, seq DESC);

CREATE TABLE IF NOT EXISTS api_keys (
    id UUID PRIMARY KEY,
    name TEXT NOT NULL,
    key_hash TEXT NOT NULL UNIQUE,
    department_id TEXT,
    scopes_json JSONB NOT NULL DEFAULT '[]'::jsonb,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    revoked_at TIMESTAMPTZ
);

CREATE INDEX IF NOT EXISTS idx_api_keys_dept
    ON api_keys (department_id);

CREATE TABLE IF NOT EXISTS tracked_issues (
    fingerprint TEXT PRIMARY KEY,
    department_id TEXT NOT NULL,
    agent_id TEXT NOT NULL,
    primary_failure_code TEXT,
    offending_tool TEXT NOT NULL,
    occurrence_count BIGINT NOT NULL DEFAULT 1,
    highest_severity TEXT NOT NULL,
    latest_status TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'open' CHECK (status IN ('open', 'resolved', 'ignored')),
    resolution_note TEXT,
    resolved_at TIMESTAMPTZ,
    triage_classification TEXT,
    triage_note TEXT,
    draft_pr_url TEXT,
    first_seen TIMESTAMPTZ NOT NULL,
    last_seen TIMESTAMPTZ NOT NULL,
    affected_users_json JSONB NOT NULL DEFAULT '[]'::jsonb,
    affected_hosts_json JSONB NOT NULL DEFAULT '[]'::jsonb,
    latest_run_id UUID NOT NULL,
    operator_summary TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_tracked_issues_dept_status
    ON tracked_issues (department_id, status, last_seen DESC);

CREATE TABLE IF NOT EXISTS suppression_rules (
    id UUID PRIMARY KEY,
    department_id TEXT NOT NULL,
    agent_id TEXT NOT NULL,
    failure_code TEXT NOT NULL,
    tool_name TEXT,
    reason TEXT NOT NULL,
    created_by TEXT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX IF NOT EXISTS idx_suppression_rules_dept_agent
    ON suppression_rules (department_id, agent_id);

CREATE TABLE IF NOT EXISTS integration_settings (
    singleton_id INTEGER PRIMARY KEY CHECK (singleton_id = 1),
    settings_json JSONB NOT NULL DEFAULT '{}'::jsonb,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

ALTER TABLE runs ENABLE ROW LEVEL SECURITY;
ALTER TABLE mission_contracts ENABLE ROW LEVEL SECURITY;
ALTER TABLE run_feedback ENABLE ROW LEVEL SECURITY;
ALTER TABLE sync_outbox ENABLE ROW LEVEL SECURITY;
ALTER TABLE audit_events ENABLE ROW LEVEL SECURITY;
ALTER TABLE api_keys ENABLE ROW LEVEL SECURITY;
ALTER TABLE tracked_issues ENABLE ROW LEVEL SECURITY;
ALTER TABLE suppression_rules ENABLE ROW LEVEL SECURITY;
ALTER TABLE integration_settings ENABLE ROW LEVEL SECURITY;
