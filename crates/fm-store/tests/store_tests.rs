use chrono::{DateTime, Duration, Utc};
use fm_core::{
    AnalyzedRun, ApiKeyRecord, ContractInvariants, CriticPolicy, CriticVerdict, DataClassification,
    DeploymentMode, EngineeringReport, FailureCode, FeedbackKind, MissionContract, OperatorReport,
    RedactedRun, RedactionSummary, RiskTier, RoleScope, RunCoverage, RunFeedback, RunFilter,
    RunIdentity, RunReport, RunStatus, Severity, Span, SpanKind, SpanStatus, SyncBundle,
    Tier1Result, VerdictStatus,
};
use fm_store::{hash_api_key, SqliteStore, Store, StoreError, GENESIS_AUDIT_HASH};
use serde_json::json;
use uuid::Uuid;

#[allow(clippy::too_many_arguments)]
fn make_analyzed_run(
    id: Uuid,
    department_id: &str,
    user_id: &str,
    host_id: &str,
    agent_id: &str,
    deployment_mode: DeploymentMode,
    started_at: DateTime<Utc>,
    duration_ms: i64,
    verdict_status: VerdictStatus,
    failure_codes: Vec<FailureCode>,
    output_item_count: Option<u64>,
    tool_calls: usize,
    token_count: Option<u64>,
    secrets_scrubbed: u32,
    has_critic: bool,
) -> AnalyzedRun {
    let ended_at = started_at + Duration::milliseconds(duration_ms);
    let identity = RunIdentity {
        department_id: department_id.to_string(),
        user_id: user_id.to_string(),
        host_id: host_id.to_string(),
        agent_id: agent_id.to_string(),
        deployment_mode,
        agent_version: Some("1.2.3".to_string()),
        model: Some("gpt-5-mini".to_string()),
    };

    let mut spans = Vec::with_capacity(tool_calls + 1);
    spans.push(Span {
        id: "span-llm-0".to_string(),
        parent_id: None,
        name: "planner".to_string(),
        kind: SpanKind::Llm,
        started_at,
        ended_at,
        status: SpanStatus::Ok,
        input: Some(json!({"prompt": "summarize"})),
        output: Some(json!({"text": "done"})),
        attributes: Default::default(),
        error: None,
    });
    for i in 0..tool_calls {
        spans.push(Span {
            id: format!("span-tool-{i}"),
            parent_id: Some("span-llm-0".to_string()),
            name: format!("fetch_page_{i}"),
            kind: if i % 2 == 0 {
                SpanKind::Tool
            } else {
                SpanKind::Http
            },
            started_at,
            ended_at,
            status: SpanStatus::Ok,
            input: None,
            output: None,
            attributes: Default::default(),
            error: None,
        });
    }

    let redaction_summary = RedactionSummary {
        secrets_scrubbed,
        categories: if secrets_scrubbed > 0 {
            vec!["api_key".to_string()]
        } else {
            vec![]
        },
        stages: vec!["local_edge".to_string()],
        ..Default::default()
    };

    let run = RedactedRun {
        id,
        identity: identity.clone(),
        started_at,
        ended_at,
        status: RunStatus::Ok,
        spans,
        final_output: json!({"ok": true}),
        output_item_count,
        token_count,
        mission_override: None,
        attributes: Default::default(),
        redaction_summary: redaction_summary.clone(),
        sample: false,
    };

    let severity = match verdict_status {
        VerdictStatus::Healthy => Severity::Info,
        VerdictStatus::Caveat => Severity::Medium,
        VerdictStatus::SilentFailure => Severity::High,
    };

    let critic = if has_critic {
        Some(CriticVerdict {
            status: verdict_status,
            failure_codes: failure_codes.clone(),
            confidence: 0.91,
            operator_summary: "Critic checked the run.".to_string(),
            engineering_diagnosis: "Detailed diagnosis.".to_string(),
            offending_span_ids: vec!["span-tool-0".to_string()],
            provider: "mock-critic".to_string(),
        })
    } else {
        None
    };

    let report = RunReport {
        run_id: id,
        status: verdict_status,
        operator: OperatorReport {
            badge: verdict_status.badge().to_string(),
            what_happened: format!("Run status: {:?}", verdict_status),
            impact: "Moderate".to_string(),
            next_step: "Inspect spans".to_string(),
        },
        engineering: EngineeringReport {
            failure_codes,
            severity,
            confidence: 0.88,
            evidence_summary: "Evidence collected.".to_string(),
            span_ids: vec!["span-llm-0".to_string()],
            baseline: None,
            tier1_findings: vec![],
            critic: critic.clone(),
            redaction_summary,
            identity,
        },
        generated_at: ended_at,
    };

    AnalyzedRun {
        run,
        tier1: Tier1Result::healthy(),
        critic,
        report,
    }
}

#[tokio::test]
async fn save_upsert_get_and_list_runs_with_all_filters_and_pagination() {
    let store = SqliteStore::in_memory().await.unwrap();
    let base = Utc::now() - Duration::minutes(30);

    let r1 = make_analyzed_run(
        Uuid::new_v4(),
        "finance",
        "alice",
        "laptop-1",
        "invoice-bot",
        DeploymentMode::Local,
        base,
        1500,
        VerdictStatus::Healthy,
        vec![],
        Some(42),
        3,
        Some(1200),
        2,
        false,
    );
    let r2 = make_analyzed_run(
        Uuid::new_v4(),
        "finance",
        "bob",
        "cloud-node-1",
        "invoice-bot",
        DeploymentMode::Cloud,
        base + Duration::minutes(1),
        2400,
        VerdictStatus::Caveat,
        vec![FailureCode::BaselineVolumeDrop],
        Some(12),
        2,
        Some(900),
        0,
        true,
    );
    let r3 = make_analyzed_run(
        Uuid::new_v4(),
        "finance",
        "alice",
        "laptop-2",
        "recon-bot",
        DeploymentMode::HubSynced,
        base + Duration::minutes(2),
        3100,
        VerdictStatus::SilentFailure,
        vec![FailureCode::SilentPaginationTruncation],
        Some(5),
        4,
        Some(2100),
        5,
        true,
    );
    let r4 = make_analyzed_run(
        Uuid::new_v4(),
        "legal",
        "carol",
        "laptop-1",
        "contract-bot",
        DeploymentMode::Local,
        base + Duration::minutes(3),
        900,
        VerdictStatus::Healthy,
        vec![],
        Some(10),
        1,
        Some(500),
        1,
        false,
    );

    for r in [&r1, &r2, &r3, &r4] {
        store.save_analyzed_run(r).await.unwrap();
    }

    // Add feedback to r1 BEFORE upserting r1 again, to verify upsert preserves feedback.
    let fb = RunFeedback {
        run_id: r1.run.id,
        kind: FeedbackKind::ExpectedBehavior,
        note: Some("Looks good".to_string()),
        actor: "alice".to_string(),
        created_at: Utc::now(),
    };
    store.add_feedback(&fb, Some("finance")).await.unwrap();

    // Direct save_analyzed_run is strictly immutable: same-department overwrite is rejected.
    let mut r1_updated = r1.clone();
    r1_updated.report.operator.what_happened = "Attempted overwrite".to_string();
    assert!(matches!(
        store.save_analyzed_run(&r1_updated).await,
        Err(StoreError::Conflict(_))
    ));

    // Cross-department ID reuse must be rejected on both save_analyzed_run and save_synced_run.
    let mut r1_hijack = r1.clone();
    r1_hijack.run.identity.department_id = "evil-dept".to_string();
    assert!(matches!(
        store.save_analyzed_run(&r1_hijack).await,
        Err(StoreError::Conflict(_))
    ));
    assert!(matches!(
        store.save_synced_run(&r1_hijack).await,
        Err(StoreError::Conflict(_))
    ));

    // Same-department save_synced_run is an idempotent no-op that never overwrites verdicts or drops feedback.
    assert!(!store.save_synced_run(&r1_updated).await.unwrap());

    let fetched = store
        .get_analyzed_run(r1.run.id, Some("finance"))
        .await
        .unwrap()
        .expect("run should exist");
    assert_eq!(fetched, r1);

    // Ordering: started_at DESC (r4, r3, r2, r1) and accurate count_runs ignoring pagination.
    let all = store.list_runs(&RunFilter::default()).await.unwrap();
    let total = store.count_runs(&RunFilter::default()).await.unwrap();
    assert_eq!(all.len(), 4);
    assert_eq!(total, 4);
    let paged = store
        .list_runs(&RunFilter {
            limit: Some(2),
            offset: Some(0),
            ..RunFilter::default()
        })
        .await
        .unwrap();
    assert_eq!(paged.len(), 2);
    assert_eq!(
        store
            .count_runs(&RunFilter {
                limit: Some(2),
                offset: Some(0),
                ..RunFilter::default()
            })
            .await
            .unwrap(),
        4
    );
    assert_eq!(all[0].run_id, r4.run.id);
    assert_eq!(all[1].run_id, r3.run.id);
    assert_eq!(all[2].run_id, r2.run.id);
    assert_eq!(all[3].run_id, r1.run.id);
    assert_eq!(all[3].feedback_count, 1);
    assert!(all[2].has_critic);
    assert!(!all[3].has_critic);

    // Filter by department_id
    let dept_runs = store
        .list_runs(&RunFilter {
            department_id: Some("finance".to_string()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(dept_runs.len(), 3);

    // Filter by user_id
    let user_runs = store
        .list_runs(&RunFilter {
            user_id: Some("alice".to_string()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(user_runs.len(), 2);

    // Filter by agent_id
    let agent_runs = store
        .list_runs(&RunFilter {
            agent_id: Some("invoice-bot".to_string()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(agent_runs.len(), 2);

    // Filter by host_id
    let host_runs = store
        .list_runs(&RunFilter {
            host_id: Some("laptop-1".to_string()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(host_runs.len(), 2);

    // Filter by deployment_mode
    let cloud_runs = store
        .list_runs(&RunFilter {
            deployment_mode: Some(DeploymentMode::Cloud),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(cloud_runs.len(), 1);
    assert_eq!(cloud_runs[0].run_id, r2.run.id);

    // Filter by verdict status
    let sf_runs = store
        .list_runs(&RunFilter {
            status: Some(VerdictStatus::SilentFailure),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(sf_runs.len(), 1);
    assert_eq!(sf_runs[0].run_id, r3.run.id);

    // Pagination limit / offset
    let page = store
        .list_runs(&RunFilter {
            limit: Some(2),
            offset: Some(1),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(page.len(), 2);
    assert_eq!(page[0].run_id, r3.run.id);
    assert_eq!(page[1].run_id, r2.run.id);
}

#[tokio::test]
async fn strict_department_isolation() {
    let store = SqliteStore::in_memory().await.unwrap();
    let now = Utc::now();

    let run_a = make_analyzed_run(
        Uuid::new_v4(),
        "dept-a",
        "u-a",
        "host-a",
        "agent-a",
        DeploymentMode::Local,
        now,
        1000,
        VerdictStatus::Healthy,
        vec![],
        Some(20),
        2,
        Some(500),
        1,
        false,
    );
    let run_b = make_analyzed_run(
        Uuid::new_v4(),
        "dept-b",
        "u-b",
        "host-b",
        "agent-b",
        DeploymentMode::Cloud,
        now + Duration::seconds(5),
        1500,
        VerdictStatus::SilentFailure,
        vec![FailureCode::SwallowedToolError],
        Some(0),
        3,
        Some(800),
        7,
        true,
    );

    store.save_analyzed_run(&run_a).await.unwrap();
    store.save_analyzed_run(&run_b).await.unwrap();

    // Seed feedback on dept-b run using dept-b scope
    let fb_b = RunFeedback {
        run_id: run_b.run.id,
        kind: FeedbackKind::ConfirmFailure,
        note: Some("Confirmed".to_string()),
        actor: "u-b".to_string(),
        created_at: Utc::now(),
    };
    store.add_feedback(&fb_b, Some("dept-b")).await.unwrap();

    // Department A cannot get_analyzed_run for Department B
    assert!(store
        .get_analyzed_run(run_b.run.id, Some("dept-a"))
        .await
        .unwrap()
        .is_none());
    // Department B and unscoped admin can
    assert!(store
        .get_analyzed_run(run_b.run.id, Some("dept-b"))
        .await
        .unwrap()
        .is_some());
    assert!(store
        .get_analyzed_run(run_b.run.id, None)
        .await
        .unwrap()
        .is_some());

    // Department A cannot add_feedback to Department B run
    let cross_fb = RunFeedback {
        run_id: run_b.run.id,
        kind: FeedbackKind::EscalateToEngineering,
        note: Some("Unauthorized attempt".to_string()),
        actor: "u-a".to_string(),
        created_at: Utc::now(),
    };
    let err = store
        .add_feedback(&cross_fb, Some("dept-a"))
        .await
        .unwrap_err();
    assert!(matches!(err, StoreError::NotFound(_)));

    // Department A cannot list_feedback for Department B run
    let cross_list = store
        .list_feedback(run_b.run.id, Some("dept-a"))
        .await
        .unwrap();
    assert!(cross_list.is_empty());

    // Department B sees its own feedback
    let own_list = store
        .list_feedback(run_b.run.id, Some("dept-b"))
        .await
        .unwrap();
    assert_eq!(own_list.len(), 1);
    assert_eq!(own_list[0].actor, "u-b");

    // list_runs scoped to dept-a only shows dept-a
    let dept_a_runs = store
        .list_runs(&RunFilter {
            department_id: Some("dept-a".to_string()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(dept_a_runs.len(), 1);
    assert_eq!(dept_a_runs[0].run_id, run_a.run.id);

    // get_fleet_summary(Some("dept-a")) excludes all dept-b runs/metrics
    let fleet_a = store.get_fleet_summary(Some("dept-a")).await.unwrap();
    assert_eq!(fleet_a.total_runs, 1);
    assert_eq!(fleet_a.healthy_runs, 1);
    assert_eq!(fleet_a.silent_failure_runs, 0);
    assert_eq!(fleet_a.total_secrets_scrubbed, 1);
    assert_eq!(fleet_a.unique_agents, 1);
    assert_eq!(fleet_a.unique_hosts, 1);
    assert!(fleet_a.top_failure_codes.is_empty());
    assert_eq!(fleet_a.agents.len(), 1);
    assert_eq!(fleet_a.agents[0].department_id, "dept-a");
    assert_eq!(fleet_a.agents[0].agent_id, "agent-a");
}

#[tokio::test]
async fn baseline_samples_exclude_silent_failures_and_respect_recency() {
    let store = SqliteStore::in_memory().await.unwrap();
    let base = Utc::now() - Duration::minutes(10);

    // Oldest healthy
    let r1 = make_analyzed_run(
        Uuid::new_v4(),
        "ops",
        "u1",
        "h1",
        "crawler",
        DeploymentMode::Cloud,
        base,
        1000,
        VerdictStatus::Healthy,
        vec![],
        Some(100),
        5,
        Some(3000),
        0,
        false,
    );
    // Silent failure (MUST be excluded from baseline!)
    let r2 = make_analyzed_run(
        Uuid::new_v4(),
        "ops",
        "u1",
        "h1",
        "crawler",
        DeploymentMode::Cloud,
        base + Duration::minutes(1),
        500,
        VerdictStatus::SilentFailure,
        vec![FailureCode::ZeroResultAnomaly],
        Some(0),
        1,
        Some(400),
        0,
        true,
    );
    // Caveat (included because verdict_status != 'silent_failure')
    let r3 = make_analyzed_run(
        Uuid::new_v4(),
        "ops",
        "u1",
        "h1",
        "crawler",
        DeploymentMode::Cloud,
        base + Duration::minutes(2),
        1200,
        VerdictStatus::Caveat,
        vec![FailureCode::BaselineVolumeDrop],
        Some(80),
        4,
        Some(2800),
        0,
        false,
    );
    // Newest healthy
    let r4 = make_analyzed_run(
        Uuid::new_v4(),
        "ops",
        "u1",
        "h1",
        "crawler",
        DeploymentMode::Cloud,
        base + Duration::minutes(3),
        1100,
        VerdictStatus::Healthy,
        vec![],
        Some(110),
        6,
        Some(3200),
        0,
        false,
    );
    // Different agent in same dept (excluded)
    let other_agent = make_analyzed_run(
        Uuid::new_v4(),
        "ops",
        "u1",
        "h1",
        "other-bot",
        DeploymentMode::Cloud,
        base + Duration::minutes(4),
        900,
        VerdictStatus::Healthy,
        vec![],
        Some(999),
        9,
        Some(9999),
        0,
        false,
    );

    for r in [&r1, &r2, &r3, &r4, &other_agent] {
        store.save_analyzed_run(r).await.unwrap();
    }

    let samples = store.get_baseline_samples("ops", "crawler", 10).await.unwrap();
    assert_eq!(samples.len(), 3);
    // Ordered most recent first: r4, r3, r1 (r2 silent failure skipped)
    assert_eq!(samples[0].output_item_count, Some(110));
    assert_eq!(samples[0].tool_call_count, 6);
    assert_eq!(samples[0].duration_ms, 1100);
    assert_eq!(samples[0].token_count, Some(3200));

    assert_eq!(samples[1].output_item_count, Some(80));
    assert_eq!(samples[1].tool_call_count, 4);

    assert_eq!(samples[2].output_item_count, Some(100));
    assert_eq!(samples[2].tool_call_count, 5);

    // Limit respected
    let top2 = store.get_baseline_samples("ops", "crawler", 2).await.unwrap();
    assert_eq!(top2.len(), 2);
    assert_eq!(top2[0].output_item_count, Some(110));
    assert_eq!(top2[1].output_item_count, Some(80));
}

#[tokio::test]
async fn mission_contracts_save_get_upsert_and_scoped_list() {
    let store = SqliteStore::in_memory().await.unwrap();

    let c1 = MissionContract {
        agent_id: "billing-agent".to_string(),
        mission: "Reconcile all daily invoices without skipping pages.".to_string(),
        department: "finance".to_string(),
        risk_tier: RiskTier::High,
        data_classification: DataClassification::Restricted,
        invariants: ContractInvariants {
            min_output_count: Some(10),
            max_output_count: Some(10_000),
            required_tools: vec!["fetch_invoices".to_string()],
            max_swallowed_errors: 0,
            require_pagination_exhaustion: true,
            disallow_zero_results: true,
        },
        critic_policy: CriticPolicy::OnFlagOnly,
        ..Default::default()
    };

    let c2 = MissionContract {
        agent_id: "triage-agent".to_string(),
        mission: "Classify incoming tickets.".to_string(),
        department: "support".to_string(),
        risk_tier: RiskTier::Medium,
        data_classification: DataClassification::Standard,
        invariants: ContractInvariants::default(),
        critic_policy: CriticPolicy::SamplePct { pct: 0.25 },
        ..Default::default()
    };

    store.save_contract(&c1).await.unwrap();
    store.save_contract(&c2).await.unwrap();

    let got = store
        .get_contract("finance", "billing-agent")
        .await
        .unwrap()
        .expect("contract should exist");
    assert_eq!(got, c1);

    assert!(store
        .get_contract("finance", "nonexistent")
        .await
        .unwrap()
        .is_none());

    // Upsert existing contract
    let mut c1_v2 = c1.clone();
    c1_v2.mission = "Updated mission v2".to_string();
    c1_v2.risk_tier = RiskTier::Critical;
    c1_v2.critic_policy = CriticPolicy::Always;
    store.save_contract(&c1_v2).await.unwrap();

    let got_v2 = store
        .get_contract("finance", "billing-agent")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(got_v2, c1_v2);

    // Department scoping on list_contracts
    let finance_contracts = store.list_contracts(Some("finance")).await.unwrap();
    assert_eq!(finance_contracts.len(), 1);
    assert_eq!(finance_contracts[0], c1_v2);

    let all_contracts = store.list_contracts(None).await.unwrap();
    assert_eq!(all_contracts.len(), 2);

    // Deleting answers with the contract as it was, only in its own department, once.
    assert!(store
        .delete_contract("support", "billing-agent")
        .await
        .unwrap()
        .is_none());
    let removed = store
        .delete_contract("finance", "billing-agent")
        .await
        .unwrap()
        .expect("the contract was there");
    assert_eq!(removed, c1_v2);
    assert!(store
        .get_contract("finance", "billing-agent")
        .await
        .unwrap()
        .is_none());
    assert!(store
        .delete_contract("finance", "billing-agent")
        .await
        .unwrap()
        .is_none());
    assert_eq!(store.list_contracts(None).await.unwrap(), vec![c2]);
}

#[tokio::test]
async fn feedback_lifecycle_and_run_summary_feedback_count() {
    let store = SqliteStore::in_memory().await.unwrap();
    let run = make_analyzed_run(
        Uuid::new_v4(),
        "eng",
        "dev1",
        "mac-1",
        "pr-reviewer",
        DeploymentMode::Local,
        Utc::now(),
        800,
        VerdictStatus::Caveat,
        vec![FailureCode::PrematureTermination],
        Some(3),
        2,
        Some(600),
        0,
        false,
    );
    store.save_analyzed_run(&run).await.unwrap();

    let t0 = Utc::now();
    let fb1 = RunFeedback {
        run_id: run.run.id,
        kind: FeedbackKind::ConfirmFailure,
        note: Some("Missed last two files".to_string()),
        actor: "dev1".to_string(),
        created_at: t0,
    };
    let fb2 = RunFeedback {
        run_id: run.run.id,
        kind: FeedbackKind::EscalateToEngineering,
        note: None,
        actor: "lead".to_string(),
        created_at: t0 + Duration::seconds(10),
    };

    store.add_feedback(&fb1, Some("eng")).await.unwrap();
    store.add_feedback(&fb2, None).await.unwrap();

    // Nonexistent run returns NotFound
    let bad_fb = RunFeedback {
        run_id: Uuid::new_v4(),
        kind: FeedbackKind::ConfirmFailure,
        note: None,
        actor: "dev1".to_string(),
        created_at: Utc::now(),
    };
    assert!(matches!(
        store.add_feedback(&bad_fb, None).await,
        Err(StoreError::NotFound(_))
    ));

    let feedback_list = store.list_feedback(run.run.id, Some("eng")).await.unwrap();
    assert_eq!(feedback_list.len(), 2);
    assert_eq!(feedback_list[0], fb1);
    assert_eq!(feedback_list[1], fb2);

    let summaries = store
        .list_runs(&RunFilter {
            department_id: Some("eng".to_string()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(summaries.len(), 1);
    assert_eq!(summaries[0].feedback_count, 2);
}

#[tokio::test]
async fn list_escalations_returns_only_engineering_notes_newest_first() {
    let store = SqliteStore::in_memory().await.unwrap();
    let t0 = Utc::now() - Duration::minutes(30);

    let failing = make_analyzed_run(
        Uuid::new_v4(),
        "sales",
        "alice",
        "mac-1",
        "lead-agent",
        DeploymentMode::Local,
        t0,
        800,
        VerdictStatus::SilentFailure,
        vec![FailureCode::SwallowedToolError],
        Some(10),
        2,
        Some(600),
        0,
        false,
    );
    let healthy = make_analyzed_run(
        Uuid::new_v4(),
        "sales",
        "bob",
        "mac-2",
        "renewal-agent",
        DeploymentMode::Local,
        t0,
        800,
        VerdictStatus::Healthy,
        vec![],
        Some(40),
        2,
        Some(600),
        0,
        false,
    );
    store.save_analyzed_run(&failing).await.unwrap();
    store.save_analyzed_run(&healthy).await.unwrap();

    assert!(store.list_escalations(None, 50).await.unwrap().is_empty());

    let feedback = |run_id: Uuid, kind: FeedbackKind, note: &str, actor: &str, secs: i64| RunFeedback {
        run_id,
        kind,
        note: Some(note.to_string()),
        actor: actor.to_string(),
        created_at: t0 + Duration::seconds(secs),
    };
    let older = feedback(
        failing.run.id,
        FeedbackKind::EscalateToEngineering,
        "Expected about 900 leads",
        "alice",
        60,
    );
    let confirm = feedback(
        failing.run.id,
        FeedbackKind::ConfirmFailure,
        "Confirmed",
        "alice",
        90,
    );
    let newer = feedback(
        healthy.run.id,
        FeedbackKind::EscalateToEngineering,
        "Marked verified but two renewals are missing",
        "bob",
        120,
    );
    for fb in [&older, &confirm, &newer] {
        store.add_feedback(fb, None).await.unwrap();
    }

    let all = store.list_escalations(None, 50).await.unwrap();
    assert_eq!(all.len(), 2, "only Send to Engineering notes are listed");

    assert_eq!(all[0].run_id, healthy.run.id);
    assert_eq!(all[0].note.as_deref(), Some("Marked verified but two renewals are missing"));
    assert_eq!(all[0].actor, "bob");
    assert_eq!(all[0].created_at, newer.created_at);
    assert_eq!(all[0].department_id, "sales");
    assert_eq!(all[0].agent_id, "renewal-agent");
    assert_eq!(all[0].user_id, "bob");
    assert_eq!(all[0].verdict_status, VerdictStatus::Healthy);

    assert_eq!(all[1].run_id, failing.run.id);
    assert_eq!(all[1].agent_id, "lead-agent");
    assert_eq!(all[1].verdict_status, VerdictStatus::SilentFailure);

    let limited = store.list_escalations(None, 1).await.unwrap();
    assert_eq!(limited.len(), 1);
    assert_eq!(limited[0].run_id, healthy.run.id);
}

#[tokio::test]
async fn list_escalations_respects_department_scope() {
    let store = SqliteStore::in_memory().await.unwrap();
    let now = Utc::now();

    let mut run_ids = Vec::new();
    for (dept, agent) in [("sales", "lead-agent"), ("finance", "ledger-agent")] {
        let run = make_analyzed_run(
            Uuid::new_v4(),
            dept,
            "user",
            "host",
            agent,
            DeploymentMode::Local,
            now,
            500,
            VerdictStatus::Caveat,
            vec![FailureCode::PrematureTermination],
            Some(3),
            1,
            None,
            0,
            false,
        );
        store.save_analyzed_run(&run).await.unwrap();
        store
            .add_feedback(
                &RunFeedback {
                    run_id: run.run.id,
                    kind: FeedbackKind::EscalateToEngineering,
                    note: None,
                    actor: "user".to_string(),
                    created_at: now,
                },
                None,
            )
            .await
            .unwrap();
        run_ids.push(run.run.id);
    }

    let sales = store.list_escalations(Some("sales"), 50).await.unwrap();
    assert_eq!(sales.len(), 1);
    assert_eq!(sales[0].run_id, run_ids[0]);
    assert_eq!(sales[0].department_id, "sales");
    assert_eq!(sales[0].note, None);

    let finance = store.list_escalations(Some("finance"), 50).await.unwrap();
    assert_eq!(finance.len(), 1);
    assert_eq!(finance[0].run_id, run_ids[1]);

    assert!(store.list_escalations(Some("ops"), 50).await.unwrap().is_empty());
    assert_eq!(store.list_escalations(None, 50).await.unwrap().len(), 2);
}

#[tokio::test]
async fn fleet_summary_aggregation_accuracy() {
    let store = SqliteStore::in_memory().await.unwrap();

    // Empty store returns zeroed summary
    let empty = store.get_fleet_summary(None).await.unwrap();
    assert_eq!(empty.total_runs, 0);
    assert_eq!(empty.unique_agents, 0);
    assert_eq!(empty.unique_hosts, 0);
    assert!(empty.top_failure_codes.is_empty());
    assert!(empty.agents.is_empty());

    let t0 = Utc::now() - Duration::minutes(20);

    // Agent 1 (finance / collector): Local + HubSynced on host-1 & host-2, outputs: 10, 30, None -> avg 20.0
    let a1_r1 = make_analyzed_run(
        Uuid::new_v4(),
        "finance",
        "alice",
        "host-1",
        "collector",
        DeploymentMode::Local,
        t0,
        1000,
        VerdictStatus::Healthy,
        vec![],
        Some(10),
        2,
        Some(500),
        3,
        false,
    );
    let a1_r2 = make_analyzed_run(
        Uuid::new_v4(),
        "finance",
        "alice",
        "host-2",
        "collector",
        DeploymentMode::HubSynced,
        t0 + Duration::minutes(2),
        2000,
        VerdictStatus::SilentFailure,
        vec![
            FailureCode::SilentPaginationTruncation,
            FailureCode::SwallowedToolError,
        ],
        Some(30),
        3,
        Some(700),
        4,
        true,
    );
    let a1_r3 = make_analyzed_run(
        Uuid::new_v4(),
        "finance",
        "bob",
        "host-1",
        "collector",
        DeploymentMode::Local,
        t0 + Duration::minutes(5),
        1500,
        VerdictStatus::Caveat,
        vec![FailureCode::SilentPaginationTruncation],
        None,
        1,
        None,
        2,
        false,
    );

    // Agent 2 (ops / monitor): Cloud on host-3, outputs: None -> avg None
    let a2_r1 = make_analyzed_run(
        Uuid::new_v4(),
        "ops",
        "carol",
        "host-3",
        "monitor",
        DeploymentMode::Cloud,
        t0 + Duration::minutes(3),
        500,
        VerdictStatus::SilentFailure,
        vec![
            FailureCode::SilentPaginationTruncation,
            FailureCode::ZeroResultAnomaly,
        ],
        None,
        1,
        Some(200),
        1,
        true,
    );

    for r in [&a1_r1, &a1_r2, &a1_r3, &a2_r1] {
        store.save_analyzed_run(r).await.unwrap();
    }

    let summary = store.get_fleet_summary(None).await.unwrap();
    assert_eq!(summary.total_runs, 4);
    assert_eq!(summary.healthy_runs, 1);
    assert_eq!(summary.caveat_runs, 1);
    assert_eq!(summary.silent_failure_runs, 2);
    assert_eq!(summary.total_secrets_scrubbed, 10);
    assert_eq!(summary.unique_agents, 2);
    assert_eq!(summary.unique_hosts, 3);
    assert_eq!(summary.local_runs, 2);
    assert_eq!(summary.cloud_runs, 1);
    assert_eq!(summary.hub_synced_runs, 1);

    // Top failure codes sorted descending:
    // SilentPaginationTruncation: 3, SwallowedToolError: 1, ZeroResultAnomaly: 1
    assert_eq!(summary.top_failure_codes.len(), 3);
    assert_eq!(
        summary.top_failure_codes[0].code,
        FailureCode::SilentPaginationTruncation
    );
    assert_eq!(summary.top_failure_codes[0].count, 3);
    assert_eq!(summary.top_failure_codes[1].count, 1);
    assert_eq!(summary.top_failure_codes[2].count, 1);

    // Per-agent summaries
    assert_eq!(summary.agents.len(), 2);

    let collector = summary
        .agents
        .iter()
        .find(|a| a.department_id == "finance" && a.agent_id == "collector")
        .expect("collector summary");
    assert_eq!(
        collector.deployment_modes,
        vec![DeploymentMode::Local, DeploymentMode::HubSynced]
    );
    assert_eq!(collector.hosts, vec!["host-1".to_string(), "host-2".to_string()]);
    assert_eq!(collector.total_runs, 3);
    assert_eq!(collector.healthy_runs, 1);
    assert_eq!(collector.caveat_runs, 1);
    assert_eq!(collector.silent_failure_runs, 1);
    assert_eq!(collector.secrets_scrubbed, 9);
    assert_eq!(collector.avg_output_count, Some(20.0));
    assert_eq!(collector.last_seen_at, a1_r3.run.ended_at);

    let monitor = summary
        .agents
        .iter()
        .find(|a| a.department_id == "ops" && a.agent_id == "monitor")
        .expect("monitor summary");
    assert_eq!(monitor.deployment_modes, vec![DeploymentMode::Cloud]);
    assert_eq!(monitor.hosts, vec!["host-3".to_string()]);
    assert_eq!(monitor.total_runs, 1);
    assert_eq!(monitor.silent_failure_runs, 1);
    assert_eq!(monitor.secrets_scrubbed, 1);
    assert_eq!(monitor.avg_output_count, None);
    assert_eq!(monitor.last_seen_at, a2_r1.run.ended_at);
}

/// A run for the coverage tests: `coverage` is what the checks recorded, or `None` for a
/// run stored before coverage was counted.
fn run_with_coverage(
    department_id: &str,
    agent_id: &str,
    started_at: DateTime<Utc>,
    verdict_status: VerdictStatus,
    coverage: Option<RunCoverage>,
) -> AnalyzedRun {
    let mut analyzed = make_analyzed_run(
        Uuid::new_v4(),
        department_id,
        "alice",
        "host-1",
        agent_id,
        DeploymentMode::Local,
        started_at,
        1000,
        verdict_status,
        vec![],
        None,
        2,
        None,
        0,
        false,
    );
    analyzed.tier1.coverage = coverage;
    analyzed
}

fn coverage(tool_calls: u64, inspected: u64, skipped_workspace: u64) -> RunCoverage {
    RunCoverage {
        tool_calls,
        inspected,
        skipped_workspace,
        without_result: tool_calls - inspected - skipped_workspace,
        closing_message_captured: true,
        volume_baseline_applied: false,
        mission_rules_not_checked: vec![],
        ..RunCoverage::default()
    }
}

#[tokio::test]
async fn run_list_carries_coverage_and_counts_split_clean_runs() {
    let store = SqliteStore::in_memory().await.unwrap();
    let t0 = Utc::now() - Duration::minutes(30);

    // finance / reader: one verified, one with nothing to check, one stored before
    // coverage was counted, and one flagged run whose coverage also shows nothing checked.
    let verified = run_with_coverage(
        "finance",
        "reader",
        t0,
        VerdictStatus::Healthy,
        Some(RunCoverage {
            mission_rules_not_checked: vec!["Only enterprise leads".to_string()],
            ..coverage(5, 3, 1)
        }),
    );
    let nothing = run_with_coverage(
        "finance",
        "reader",
        t0 + Duration::minutes(1),
        VerdictStatus::Healthy,
        Some(coverage(4, 0, 4)),
    );
    let before_coverage =
        run_with_coverage("finance", "reader", t0 + Duration::minutes(2), VerdictStatus::Healthy, None);
    let flagged = run_with_coverage(
        "finance",
        "reader",
        t0 + Duration::minutes(3),
        VerdictStatus::Caveat,
        Some(coverage(2, 0, 0)),
    );
    // ops / writer: one run with nothing to check.
    let other = run_with_coverage(
        "ops",
        "writer",
        t0 + Duration::minutes(4),
        VerdictStatus::Healthy,
        Some(coverage(0, 0, 0)),
    );
    for run in [&verified, &nothing, &before_coverage, &flagged, &other] {
        store.save_analyzed_run(run).await.unwrap();
    }

    // The run list gives the stored figures for each run, and nothing for the old one.
    let listed = store.list_runs(&RunFilter::default()).await.unwrap();
    assert_eq!(listed.len(), 5);
    let by_id = |id: Uuid| listed.iter().find(|r| r.run_id == id).expect("listed run");
    assert_eq!(by_id(verified.run.id).coverage, verified.tier1.coverage);
    assert_eq!(
        by_id(verified.run.id).coverage.as_ref().unwrap().mission_rules_not_checked,
        vec!["Only enterprise leads".to_string()]
    );
    assert_eq!(by_id(nothing.run.id).coverage, Some(coverage(4, 0, 4)));
    assert_eq!(by_id(before_coverage.run.id).coverage, None);
    assert_eq!(by_id(flagged.run.id).coverage, Some(coverage(2, 0, 0)));
    assert_eq!(by_id(other.run.id).coverage, Some(coverage(0, 0, 0)));

    // The fleet summary splits clean runs. A run stored before coverage was counted keeps
    // the label it had (verified), and a flagged run is never counted as nothing to check.
    let fleet = store.get_fleet_summary(None).await.unwrap();
    assert_eq!(fleet.total_runs, 5);
    assert_eq!(fleet.healthy_runs, 4);
    assert_eq!(fleet.verified_runs, 2);
    assert_eq!(fleet.nothing_to_check_runs, 2);
    assert_eq!(fleet.caveat_runs, 1);
    assert_eq!(fleet.healthy_runs, fleet.verified_runs + fleet.nothing_to_check_runs);

    let reader = fleet.agents.iter().find(|a| a.agent_id == "reader").unwrap();
    assert_eq!(reader.healthy_runs, 3);
    assert_eq!(reader.verified_runs, 2);
    assert_eq!(reader.nothing_to_check_runs, 1);
    let writer = fleet.agents.iter().find(|a| a.agent_id == "writer").unwrap();
    assert_eq!(writer.healthy_runs, 1);
    assert_eq!(writer.verified_runs, 0);
    assert_eq!(writer.nothing_to_check_runs, 1);

    let finance = store.get_fleet_summary(Some("finance")).await.unwrap();
    assert_eq!(finance.healthy_runs, 3);
    assert_eq!(finance.verified_runs, 2);
    assert_eq!(finance.nothing_to_check_runs, 1);

    // The daily counts carry the same split.
    let daily = store
        .daily_run_counts(t0 - Duration::days(2), None)
        .await
        .unwrap();
    let sum = |agent: &str| {
        daily
            .iter()
            .filter(|c| c.agent_id == agent)
            .fold((0, 0, 0), |acc, c| (acc.0 + c.runs, acc.1 + c.flagged, acc.2 + c.nothing_to_check))
    };
    assert_eq!(sum("reader"), (4, 1, 1));
    assert_eq!(sum("writer"), (1, 0, 1));
    let scoped = store
        .daily_run_counts(t0 - Duration::days(2), Some("ops"))
        .await
        .unwrap();
    assert_eq!(scoped.iter().map(|c| c.nothing_to_check).sum::<u64>(), 1);
    assert!(scoped.iter().all(|c| c.department_id == "ops"));
}

#[tokio::test]
async fn offline_sync_outbox_lifecycle() {
    let store = SqliteStore::in_memory().await.unwrap();

    let r1 = make_analyzed_run(
        Uuid::new_v4(),
        "sales",
        "rep1",
        "laptop-s1",
        "crm-sync",
        DeploymentMode::Local,
        Utc::now(),
        1200,
        VerdictStatus::Healthy,
        vec![],
        Some(15),
        2,
        Some(400),
        0,
        false,
    );
    let r2 = make_analyzed_run(
        Uuid::new_v4(),
        "sales",
        "rep1",
        "laptop-s1",
        "crm-sync",
        DeploymentMode::Local,
        Utc::now() + Duration::seconds(5),
        1400,
        VerdictStatus::Caveat,
        vec![FailureCode::BaselineVolumeDrop],
        Some(2),
        2,
        Some(450),
        1,
        false,
    );

    let b1 = SyncBundle {
        analyzed: r1.clone(),
        feedback: vec![],
    };
    let b2 = SyncBundle {
        analyzed: r2.clone(),
        feedback: vec![],
    };

    let item1 = store.enqueue_sync_bundle(&b1).await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    let item2 = store.enqueue_sync_bundle(&b2).await.unwrap();

    assert_eq!(item1.run_id, r1.run.id);
    assert_eq!(item1.attempts, 0);
    assert!(item1.last_error.is_none());
    assert!(item1.synced_at.is_none());

    // Pending items ordered by created_at ASC
    let pending = store.list_pending_outbox(10).await.unwrap();
    assert_eq!(pending.len(), 2);
    assert_eq!(pending[0].id, item1.id);
    assert_eq!(pending[1].id, item2.id);

    // Payload round-trips faithfully
    let decoded: SyncBundle = serde_json::from_str(&pending[0].payload_json).unwrap();
    assert_eq!(decoded, b1);

    // Record failure increments attempts and stores last_error
    store
        .record_outbox_failure(item1.id, "connection refused")
        .await
        .unwrap();
    store
        .record_outbox_failure(item1.id, "503 hub unavailable")
        .await
        .unwrap();

    let pending_after_fail = store.list_pending_outbox(10).await.unwrap();
    assert_eq!(pending_after_fail[0].id, item1.id);
    assert_eq!(pending_after_fail[0].attempts, 2);
    assert_eq!(
        pending_after_fail[0].last_error.as_deref(),
        Some("503 hub unavailable")
    );

    // Mark synced removes item1 from pending list
    store.mark_outbox_synced(item1.id).await.unwrap();
    let remaining = store.list_pending_outbox(10).await.unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].id, item2.id);

    // Unknown IDs return NotFound
    assert!(matches!(
        store.mark_outbox_synced(Uuid::new_v4()).await,
        Err(StoreError::NotFound(_))
    ));
    assert!(matches!(
        store.record_outbox_failure(Uuid::new_v4(), "boom").await,
        Err(StoreError::NotFound(_))
    ));
}

#[tokio::test]
async fn audit_hash_chain_verification_and_tamper_detection() {
    let store = SqliteStore::in_memory().await.unwrap();

    // Empty audit log is valid
    assert!(store.verify_audit_chain().await.unwrap());

    let e1 = store
        .append_audit_event(
            "alice",
            Some("finance"),
            "run.ingest",
            "run",
            "run-1",
            json!({"secrets_scrubbed": 2}),
        )
        .await
        .unwrap();
    let e2 = store
        .append_audit_event(
            "bob",
            Some("legal"),
            "contract.upsert",
            "mission_contract",
            "legal/bot-1",
            json!({"risk_tier": "high"}),
        )
        .await
        .unwrap();
    let e3 = store
        .append_audit_event(
            "admin",
            None,
            "api_key.create",
            "api_key",
            "key-1",
            json!({"scopes": ["admin"]}),
        )
        .await
        .unwrap();

    assert_eq!(e1.seq, 1);
    assert_eq!(e1.prev_hash, GENESIS_AUDIT_HASH);
    assert_eq!(e2.seq, 2);
    assert_eq!(e2.prev_hash, e1.hash);
    assert_eq!(e3.seq, 3);
    assert_eq!(e3.prev_hash, e2.hash);

    // Verify full chain passes
    assert!(store.verify_audit_chain().await.unwrap());

    // List ordered by seq DESC and department scoped
    let all_events = store.list_audit_events(None, 10).await.unwrap();
    assert_eq!(all_events.len(), 3);
    assert_eq!(all_events[0].seq, 3);
    assert_eq!(all_events[1].seq, 2);
    assert_eq!(all_events[2].seq, 1);

    let finance_events = store.list_audit_events(Some("finance"), 10).await.unwrap();
    assert_eq!(finance_events.len(), 1);
    assert_eq!(finance_events[0].id, e1.id);

    // One action can be listed on its own, with the same department scoping.
    let by_action = store
        .list_audit_events_by_action("contract.upsert", None, 10)
        .await
        .unwrap();
    assert_eq!(by_action.len(), 1);
    assert_eq!(by_action[0].id, e2.id);
    assert!(store
        .list_audit_events_by_action("contract.upsert", Some("finance"), 10)
        .await
        .unwrap()
        .is_empty());
    assert_eq!(
        store
            .list_audit_events_by_action("run.ingest", Some("finance"), 10)
            .await
            .unwrap()
            .len(),
        1
    );

    // Directly tamper with details_json via raw pool -> MUST trigger AuditIntegrity error!
    sqlx::query("UPDATE audit_events SET details_json = ? WHERE seq = 2")
        .bind(r#"{"risk_tier":"low","tampered":true}"#)
        .execute(store.pool())
        .await
        .unwrap();

    let err = store.verify_audit_chain().await.unwrap_err();
    assert!(
        matches!(err, StoreError::AuditIntegrity(_)),
        "expected AuditIntegrity error, got {err:?}"
    );
}

#[tokio::test]
async fn audit_chain_detects_deleted_row_gap() {
    let store = SqliteStore::in_memory().await.unwrap();

    for i in 0..3 {
        store
            .append_audit_event(
                "system",
                Some("ops"),
                "sync.batch",
                "batch",
                &format!("batch-{i}"),
                json!({"idx": i}),
            )
            .await
            .unwrap();
    }
    assert!(store.verify_audit_chain().await.unwrap());

    // Delete middle row directly
    sqlx::query("DELETE FROM audit_events WHERE seq = 2")
        .execute(store.pool())
        .await
        .unwrap();

    let err = store.verify_audit_chain().await.unwrap_err();
    assert!(matches!(err, StoreError::AuditIntegrity(_)));
}

#[tokio::test]
async fn api_keys_create_find_list_and_revoke() {
    let store = SqliteStore::in_memory().await.unwrap();

    // Known SHA-256 test vector check ("hello" -> 2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824)
    assert_eq!(
        hash_api_key("hello"),
        "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"
    );

    let raw_key_1 = "fm_live_secret_finance_key_001";
    let key_hash_1 = hash_api_key(raw_key_1);
    let rec1 = ApiKeyRecord {
        id: Uuid::new_v4(),
        name: "finance-ingest".to_string(),
        key_hash: key_hash_1.clone(),
        department_id: Some("finance".to_string()),
        scopes: vec![RoleScope::Ingest, RoleScope::Operator],
        created_at: Utc::now(),
        revoked_at: None,
    };

    let raw_key_2 = "fm_live_secret_admin_key_002";
    let key_hash_2 = hash_api_key(raw_key_2);
    let rec2 = ApiKeyRecord {
        id: Uuid::new_v4(),
        name: "global-admin".to_string(),
        key_hash: key_hash_2.clone(),
        department_id: None,
        scopes: vec![RoleScope::Admin],
        created_at: Utc::now() + Duration::seconds(1),
        revoked_at: None,
    };

    store.create_api_key(&rec1).await.unwrap();
    store.create_api_key(&rec2).await.unwrap();

    // Lookup by hash succeeds for active keys
    let found = store
        .find_api_key_by_hash(&key_hash_1)
        .await
        .unwrap()
        .expect("active key should be found");
    assert_eq!(found, rec1);

    // Lookup unknown hash returns None
    assert!(store
        .find_api_key_by_hash(&hash_api_key("wrong-key"))
        .await
        .unwrap()
        .is_none());

    // Scoped listing
    let finance_keys = store.list_api_keys(Some("finance")).await.unwrap();
    assert_eq!(finance_keys.len(), 1);
    assert_eq!(finance_keys[0].id, rec1.id);

    let all_keys = store.list_api_keys(None).await.unwrap();
    assert_eq!(all_keys.len(), 2);

    // Revoke key 1 -> find_api_key_by_hash returns None
    store.revoke_api_key(rec1.id).await.unwrap();
    assert!(store
        .find_api_key_by_hash(&key_hash_1)
        .await
        .unwrap()
        .is_none());

    // Key 2 still active
    assert!(store
        .find_api_key_by_hash(&key_hash_2)
        .await
        .unwrap()
        .is_some());

    // Revoking unknown key returns NotFound
    assert!(matches!(
        store.revoke_api_key(Uuid::new_v4()).await,
        Err(StoreError::NotFound(_))
    ));
}

#[tokio::test]
async fn file_backed_sqlite_persistence_across_reconnect() {
    let dir = std::env::temp_dir().join(format!("fm-store-test-{}", Uuid::new_v4()));
    let db_path = dir.join("nested").join("failuremode.db");
    let plain_path = db_path.to_str().unwrap().to_string();

    let run = make_analyzed_run(
        Uuid::new_v4(),
        "finance",
        "alice",
        "workstation-9",
        "reconciler",
        DeploymentMode::Local,
        Utc::now(),
        1800,
        VerdictStatus::Healthy,
        vec![],
        Some(50),
        3,
        Some(1500),
        2,
        false,
    );

    let contract = MissionContract {
        agent_id: "reconciler".to_string(),
        mission: "Persist across restarts".to_string(),
        department: "finance".to_string(),
        risk_tier: RiskTier::Medium,
        data_classification: DataClassification::Standard,
        invariants: ContractInvariants::default(),
        critic_policy: CriticPolicy::OnFlagOnly,
        ..Default::default()
    };

    let api_key_hash = hash_api_key("fm_persist_test_key");
    let api_key = ApiKeyRecord {
        id: Uuid::new_v4(),
        name: "persist-key".to_string(),
        key_hash: api_key_hash.clone(),
        department_id: Some("finance".to_string()),
        scopes: vec![RoleScope::Sync],
        created_at: Utc::now(),
        revoked_at: None,
    };

    // First connection via plain filesystem path (creates nested parent dirs automatically)
    {
        let store = SqliteStore::connect(&plain_path).await.unwrap();
        store.save_analyzed_run(&run).await.unwrap();
        store.save_contract(&contract).await.unwrap();
        store.create_api_key(&api_key).await.unwrap();
        store
            .append_audit_event(
                "alice",
                Some("finance"),
                "run.save",
                "run",
                &run.run.id.to_string(),
                json!({"persisted": true}),
            )
            .await
            .unwrap();
        store
            .enqueue_sync_bundle(&SyncBundle {
                analyzed: run.clone(),
                feedback: vec![],
            })
            .await
            .unwrap();
    }

    // Reconnect using `sqlite://` URL scheme and verify everything persisted
    let sqlite_url = format!("sqlite://{plain_path}");
    {
        let store = SqliteStore::connect(&sqlite_url).await.unwrap();

        let loaded_run = store
            .get_analyzed_run(run.run.id, Some("finance"))
            .await
            .unwrap()
            .expect("run must persist across reconnect");
        assert_eq!(loaded_run, run);

        let loaded_contract = store
            .get_contract("finance", "reconciler")
            .await
            .unwrap()
            .expect("contract must persist");
        assert_eq!(loaded_contract, contract);

        let loaded_key = store
            .find_api_key_by_hash(&api_key_hash)
            .await
            .unwrap()
            .expect("api key must persist");
        assert_eq!(loaded_key, api_key);

        let pending = store.list_pending_outbox(10).await.unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].run_id, run.run.id);

        assert!(store.verify_audit_chain().await.unwrap());
        let events = store.list_audit_events(None, 10).await.unwrap();
        assert_eq!(events.len(), 1);
    }

    // Also verify `sqlite:` single-colon scheme reconnects cleanly
    let single_colon_url = format!("sqlite:{plain_path}");
    {
        let store = SqliteStore::connect(&single_colon_url).await.unwrap();
        assert!(store
            .get_analyzed_run(run.run.id, Some("finance"))
            .await
            .unwrap()
            .is_some());
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn connect_supports_sqlite_memory_url_and_rejects_empty() {
    let store = SqliteStore::connect("sqlite::memory:").await.unwrap();
    assert!(store.verify_audit_chain().await.unwrap());

    let err = SqliteStore::connect("   ").await.unwrap_err();
    assert!(matches!(err, StoreError::InvalidInput(_)));
}

#[tokio::test]
async fn concurrent_audit_appends_preserve_valid_hash_chain() {
    let dir = std::env::temp_dir().join(format!("fm-store-concurrent-{}", Uuid::new_v4()));
    let db_path = dir.join("audit.db");
    let store = SqliteStore::connect(db_path.to_str().unwrap())
        .await
        .unwrap();

    let mut handles = Vec::new();
    for i in 0..16 {
        let store_clone = store.clone();
        handles.push(tokio::spawn(async move {
            store_clone
                .append_audit_event(
                    &format!("actor-{i}"),
                    Some("ops"),
                    "run.ingest",
                    "run",
                    &format!("run-{i}"),
                    json!({"worker": i}),
                )
                .await
                .unwrap()
        }));
    }

    for h in handles {
        h.await.unwrap();
    }

    assert!(store.verify_audit_chain().await.unwrap());
    let events = store.list_audit_events(Some("ops"), 50).await.unwrap();
    assert_eq!(events.len(), 16);
    assert_eq!(events[0].seq, 16);
    assert_eq!(events[15].seq, 1);

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_run_saves_all_succeed_on_file_backed_sqlite() {
    let dir = std::env::temp_dir().join(format!("fm-store-concurrent-runs-{}", Uuid::new_v4()));
    let db_path = dir.join("runs.db");
    let store = SqliteStore::connect(db_path.to_str().unwrap())
        .await
        .unwrap();

    const WRITERS: usize = 8;
    const RUNS_PER_WRITER: usize = 25;

    let mut handles = Vec::new();
    for w in 0..WRITERS {
        let store_clone = store.clone();
        handles.push(tokio::spawn(async move {
            for _ in 0..RUNS_PER_WRITER {
                let run = make_analyzed_run(
                    Uuid::new_v4(),
                    "ops",
                    "alice",
                    "workstation-1",
                    &format!("agent-{w}"),
                    DeploymentMode::Local,
                    Utc::now(),
                    900,
                    VerdictStatus::Healthy,
                    vec![],
                    Some(10),
                    2,
                    Some(400),
                    0,
                    false,
                );
                store_clone.save_analyzed_run(&run).await?;
            }
            Ok::<(), StoreError>(())
        }));
    }

    for h in handles {
        h.await
            .unwrap()
            .expect("a concurrent save must wait for the write lock, not fail");
    }

    let stats = store.storage_stats().await.unwrap();
    assert_eq!(stats.run_count, (WRITERS * RUNS_PER_WRITER) as u64);

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn list_runs_default_limit_and_max_limit_clamping() {
    let store = SqliteStore::in_memory().await.unwrap();
    let base = Utc::now() - Duration::hours(2);

    for i in 0..55_i64 {
        let r = make_analyzed_run(
            Uuid::new_v4(),
            "dept-scale",
            "u",
            "h",
            "agent-scale",
            DeploymentMode::Cloud,
            base + Duration::seconds(i),
            100,
            VerdictStatus::Healthy,
            vec![],
            Some(1),
            1,
            Some(10),
            0,
            false,
        );
        store.save_analyzed_run(&r).await.unwrap();
    }

    // Default limit is 50
    let default_page = store.list_runs(&RunFilter::default()).await.unwrap();
    assert_eq!(default_page.len(), 50);

    // Explicit limit above 50 returns all 55; limit > 500 clamps cleanly without error
    let all = store
        .list_runs(&RunFilter {
            limit: Some(1000),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(all.len(), 55);
}

#[tokio::test]
async fn storage_stats_and_retention_pruning_preserves_audit_chain() {
    let store = SqliteStore::in_memory().await.unwrap();
    let now = Utc::now();

    let old_run = make_analyzed_run(
        Uuid::new_v4(),
        "local",
        "u1",
        "h1",
        "agent-ret",
        DeploymentMode::Local,
        now - Duration::days(30),
        100,
        VerdictStatus::Healthy,
        vec![],
        Some(10),
        1,
        Some(50),
        0,
        false,
    );
    let fresh_run = make_analyzed_run(
        Uuid::new_v4(),
        "local",
        "u1",
        "h1",
        "agent-ret",
        DeploymentMode::Local,
        now - Duration::hours(2),
        100,
        VerdictStatus::Healthy,
        vec![],
        Some(12),
        1,
        Some(60),
        0,
        false,
    );

    store.save_analyzed_run(&old_run).await.unwrap();
    store.save_analyzed_run(&fresh_run).await.unwrap();
    store
        .append_audit_event("test", Some("local"), "run.ingested", "run", &old_run.run.id.to_string(), json!({}))
        .await
        .unwrap();
    store
        .append_audit_event("test", Some("local"), "run.ingested", "run", &fresh_run.run.id.to_string(), json!({}))
        .await
        .unwrap();

    let stats_before = store.storage_stats().await.unwrap();
    assert_eq!(stats_before.run_count, 2);
    assert_eq!(stats_before.audit_event_count, 2);
    assert!(stats_before.db_size_bytes > 0);

    let pruned = store.prune_retention(Some(14), None).await.unwrap();
    assert_eq!(pruned.runs_pruned_by_age, 1);

    let stats_after = store.storage_stats().await.unwrap();
    assert_eq!(stats_after.run_count, 1);
    assert_eq!(stats_after.audit_event_count, 2, "audit events must never be pruned");
    assert!(
        store.verify_audit_chain().await.unwrap(),
        "SHA-256 audit hash chain must remain valid after retention pruning"
    );
}

fn failing_run(agent: &str, sample: bool) -> AnalyzedRun {
    let mut run = make_analyzed_run(
        Uuid::new_v4(),
        "local",
        "sample",
        "this-computer",
        agent,
        DeploymentMode::Local,
        Utc::now(),
        500,
        VerdictStatus::SilentFailure,
        vec![FailureCode::SwallowedToolError],
        Some(25),
        2,
        None,
        0,
        false,
    );
    if sample {
        run.run.mark_as_sample();
    }
    run
}

#[tokio::test]
async fn deleting_sample_runs_takes_the_marked_runs_their_notes_and_issues_and_nothing_else() {
    let store = SqliteStore::in_memory().await.unwrap();
    let name = fm_core::SAMPLE_AGENT_ID;
    let samples = [failing_run(name, true), failing_run(name, true)];
    // A real agent that happens to have the same name, and one that does not.
    let same_name = failing_run(name, false);
    let real = failing_run("billing-agent", false);
    for run in samples.iter().chain([&same_name, &real]) {
        store.save_analyzed_run(run).await.unwrap();
        store
            .add_feedback(
                &RunFeedback {
                    run_id: run.run.id,
                    kind: FeedbackKind::ConfirmFailure,
                    note: Some("seen".to_string()),
                    actor: "someone".to_string(),
                    created_at: Utc::now(),
                },
                None,
            )
            .await
            .unwrap();
    }
    store.record_issue("FM-SAMPLE01", "issues.search", &samples[0]).await.unwrap();
    store.record_issue("FM-SAMPLE01", "issues.search", &samples[1]).await.unwrap();
    store.record_issue("FM-SAMENAME", "issues.search", &same_name).await.unwrap();
    store.record_issue("FM-REAL0001", "issues.search", &real).await.unwrap();
    assert_eq!(store.count_sample_runs().await.unwrap(), 2);

    let removed = store.delete_sample_runs().await.unwrap();
    assert_eq!((removed.runs, removed.issues), (2, 1));
    assert_eq!(store.count_sample_runs().await.unwrap(), 0);

    for sample in &samples {
        assert!(store.get_analyzed_run(sample.run.id, None).await.unwrap().is_none());
        assert!(store.list_feedback(sample.run.id, None).await.unwrap().is_empty());
    }
    assert!(store.get_issue("FM-SAMPLE01").await.unwrap().is_none());
    for (kept, issue) in [(&same_name, "FM-SAMENAME"), (&real, "FM-REAL0001")] {
        assert!(store.get_analyzed_run(kept.run.id, None).await.unwrap().is_some());
        assert_eq!(store.list_feedback(kept.run.id, None).await.unwrap().len(), 1);
        assert!(store.get_issue(issue).await.unwrap().is_some());
    }

    // A second call finds nothing left.
    let again = store.delete_sample_runs().await.unwrap();
    assert_eq!((again.runs, again.issues), (0, 0));
}

#[tokio::test]
async fn the_sample_mark_is_stored_apart_from_the_run_and_the_name_decides_nothing() {
    let store = SqliteStore::in_memory().await.unwrap();
    let name = fm_core::SAMPLE_AGENT_ID;
    let label = fm_core::SAMPLE_RUN_LABEL;

    let mut sample = failing_run(name, true);
    sample.report.status = VerdictStatus::Healthy;
    sample.report.operator.what_happened = format!("{label} The search finished.");
    sample.run.output_item_count = Some(9000);
    // A real agent with the same name, whose stored report claims the label. That does not
    // make it a sample: the column does not say so.
    let mut real = failing_run(name, false);
    real.report.status = VerdictStatus::Healthy;
    real.report.operator.what_happened = format!("{label} The search finished.");
    real.report.engineering.evidence_summary = format!("{label} No finding.");
    real.run.output_item_count = Some(12);
    store.save_analyzed_run(&sample).await.unwrap();
    store.save_analyzed_run(&real).await.unwrap();
    assert_eq!(store.count_sample_runs().await.unwrap(), 1);

    let read_sample = store.get_analyzed_run(sample.run.id, None).await.unwrap().unwrap();
    assert!(read_sample.run.is_sample());
    assert!(read_sample.report.operator.what_happened.starts_with(label));
    let read_real = store.get_analyzed_run(real.run.id, None).await.unwrap().unwrap();
    assert!(!read_real.run.is_sample());
    assert_eq!(read_real.report.operator.what_happened, "The search finished.");
    assert_eq!(read_real.report.engineering.evidence_summary, "No finding.");

    let listed = store.list_runs(&RunFilter::default()).await.unwrap();
    assert_eq!(listed.len(), 2);
    for row in &listed {
        assert_eq!(row.identity.agent_id, name);
        assert_eq!(row.sample, row.run_id == sample.run.id);
        assert_eq!(row.operator_what_happened.starts_with(label), row.sample);
    }

    // One name, two rows: the agent and the sample are never added together.
    let fleet = store.get_fleet_summary(None).await.unwrap();
    let rows: Vec<_> = fleet.agents.iter().filter(|agent| agent.agent_id == name).collect();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows.iter().filter(|agent| agent.sample).count(), 1);
    assert!(rows.iter().all(|agent| agent.total_runs == 1));
    let days = store.daily_run_counts(Utc::now() - Duration::days(2), None).await.unwrap();
    assert_eq!(days.len(), 2);
    assert_eq!(days.iter().filter(|day| day.sample).count(), 1);
    assert!(days.iter().all(|day| day.runs == 1));

    // A sample is in no agent's history.
    let history = store.get_baseline_samples("local", name, 10).await.unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].output_item_count, Some(12));
}

#[tokio::test]
async fn a_database_from_before_the_sample_mark_gets_it_with_every_run_unmarked() {
    let dir = std::env::temp_dir().join(format!("fm-store-test-{}", Uuid::new_v4()));
    let path = dir.join("failuremode.db").to_str().unwrap().to_string();
    let name = fm_core::SAMPLE_AGENT_ID;
    let label = fm_core::SAMPLE_RUN_LABEL;

    // What an earlier build left behind: a run under the sample's name whose report and
    // issue both say it is a sample, in a table with no column for the mark.
    let mut old = failing_run(name, false);
    old.report.operator.what_happened = format!("{label} The agent hid a failed page.");
    {
        let store = SqliteStore::connect(&path).await.unwrap();
        store.save_analyzed_run(&old).await.unwrap();
        store.record_issue("FM-OLD00001", "issues.search", &old).await.unwrap();
        assert!(store.get_issue("FM-OLD00001").await.unwrap().unwrap().operator_summary.starts_with(label));
    }
    {
        let pool = sqlx::SqlitePool::connect(&format!("sqlite://{path}")).await.unwrap();
        sqlx::query("ALTER TABLE runs DROP COLUMN is_sample").execute(&pool).await.unwrap();
        let columns: Vec<String> = sqlx::query_scalar("SELECT name FROM pragma_table_info('runs')")
            .fetch_all(&pool)
            .await
            .unwrap();
        assert!(!columns.iter().any(|column| column == "is_sample"));
        pool.close().await;
    }

    let store = SqliteStore::connect(&path).await.unwrap();
    assert_eq!(store.count_sample_runs().await.unwrap(), 0);
    let read = store.get_analyzed_run(old.run.id, None).await.unwrap().unwrap();
    assert!(!read.run.is_sample());
    assert_eq!(read.report.operator.what_happened, "The agent hid a failed page.");
    let listed = store.list_runs(&RunFilter::default()).await.unwrap();
    assert!(!listed[0].sample);
    assert_eq!(listed[0].operator_what_happened, "The agent hid a failed page.");
    assert_eq!(
        store.get_issue("FM-OLD00001").await.unwrap().unwrap().operator_summary,
        "The agent hid a failed page."
    );

    // Removing the samples leaves it alone, and a sample made now is told apart from it.
    let removed = store.delete_sample_runs().await.unwrap();
    assert_eq!((removed.runs, removed.issues), (0, 0));
    store.save_analyzed_run(&failing_run(name, true)).await.unwrap();
    assert_eq!(store.count_sample_runs().await.unwrap(), 1);
    assert_eq!(store.delete_sample_runs().await.unwrap().runs, 1);
    assert!(store.get_analyzed_run(old.run.id, None).await.unwrap().is_some());

    drop(store);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_contract_save_that_expects_another_stored_contract_writes_nothing_even_between_two_connections() {
    let dir = std::env::temp_dir().join(format!("fm-store-contract-race-{}", Uuid::new_v4()));
    let db_path = dir.join("contracts.db");
    // Two stores on one file stand in for two FailureMode processes on one database.
    let first = SqliteStore::connect(db_path.to_str().unwrap()).await.unwrap();
    let second = SqliteStore::connect(db_path.to_str().unwrap()).await.unwrap();

    let contract = |mission: &str| MissionContract {
        agent_id: "race-agent".to_string(),
        department: "local".to_string(),
        mission: mission.to_string(),
        ..Default::default()
    };

    // A first contract: both expect none, one writes.
    let (one, two) = (contract("From the first."), contract("From the second."));
    let (a, b) = tokio::join!(
        first.save_contract_if_unchanged(&one, None),
        second.save_contract_if_unchanged(&two, None),
    );
    let (a, b) = (a.unwrap(), b.unwrap());
    assert!(a ^ b, "exactly one first save is written: {a} {b}");
    let stored = first.get_contract("local", "race-agent").await.unwrap().unwrap();
    assert_eq!(stored.mission, if a { "From the first." } else { "From the second." });

    // Then thirty rounds where both saw the same stored contract and both try to replace it.
    for round in 0..30 {
        let base = second.get_contract("local", "race-agent").await.unwrap().unwrap();
        let from_first = contract(&format!("Round {round}, from the first."));
        let from_second = contract(&format!("Round {round}, from the second."));
        let (a, b) = tokio::join!(
            first.save_contract_if_unchanged(&from_first, Some(&base)),
            second.save_contract_if_unchanged(&from_second, Some(&base)),
        );
        let (a, b) = (a.unwrap(), b.unwrap());
        assert!(a ^ b, "round {round}: exactly one save is written: {a} {b}");
        let stored = first.get_contract("local", "race-agent").await.unwrap().unwrap();
        let winner = if a { &from_first } else { &from_second };
        assert_eq!(stored.mission, winner.mission, "round {round}: the stored contract is the winner's");
    }

    // Expecting none when one is stored, and expecting one when none is stored, write nothing.
    assert!(!first.save_contract_if_unchanged(&contract("Late."), None).await.unwrap());
    let mut other = contract("Another agent.");
    other.agent_id = "nobody".to_string();
    let never = contract("Never stored.");
    assert!(!first.save_contract_if_unchanged(&other, Some(&never)).await.unwrap());
    assert!(first.get_contract("local", "nobody").await.unwrap().is_none());
    let _ = std::fs::remove_dir_all(&dir);
}
