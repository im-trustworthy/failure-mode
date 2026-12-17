//! Engineering Inbox view: tracked issues joined with the notes operators sent on them, plus
//! suggested groups of issues that look like the same problem on different agents.
//!
//! Everything here is computed when the Inbox is read. Nothing is stored beyond the feedback
//! rows and tracked issues that already exist, so a Local companion and a Hub build the same
//! view from the same data.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use chrono::{DateTime, Utc};
use fm_core::{
    AnalyzedRun, EscalationRecord, FailureCode, IssueStatus, TrackedIssue, VerdictStatus,
};
use fm_report::compute_issue_fingerprint;
use fm_store::{Store, StoreError};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::webhook::NotificationOutcome;

/// Audit action written once per escalated run with the outcome of the alert to Engineering.
/// The Inbox reads these back so the outcome stays visible on the note.
pub const ESCALATION_NOTIFIED_ACTION: &str = "escalation.notified";

/// Most recent alert outcomes considered when the Inbox is built.
const NOTIFICATION_SCAN_LIMIT: u32 = 1000;

/// `offending_tool` recorded on an issue that exists because a person disputed a run
/// FailureMode had marked healthy.
pub const OPERATOR_REPORTED_TOOL: &str = "operator_reported";

/// `offending_tool` recorded on an issue that has no single offending span.
const RUN_LEVEL_TOOL: &str = "run_level";

/// Most recent notes considered when the Inbox is built.
const ESCALATION_SCAN_LIMIT: u32 = 500;

/// Deterministic fingerprint (`FM-XXXXXXXX`) for the issue that collects operator reports on
/// healthy runs of one agent. Uses the same scheme as [`compute_issue_fingerprint`].
pub fn operator_reported_fingerprint(department_id: &str, agent_id: &str) -> String {
    reported_fingerprint(department_id, agent_id, false)
}

/// The operator-reported issue of the agent this run belongs to. A sample run has one of
/// its own, apart from every real agent's.
pub fn operator_reported_fingerprint_of(analyzed: &AnalyzedRun) -> String {
    reported_fingerprint(
        &analyzed.run.identity.department_id,
        &analyzed.run.identity.agent_id,
        analyzed.run.is_sample(),
    )
}

fn reported_fingerprint(department_id: &str, agent_id: &str, sample: bool) -> String {
    let mut hasher = Sha256::new();
    if sample {
        hasher.update(fm_report::SAMPLE_ISSUE_MARK);
    }
    hasher.update(department_id.trim().to_ascii_lowercase().as_bytes());
    hasher.update(b"|");
    hasher.update(agent_id.trim().to_ascii_lowercase().as_bytes());
    hasher.update(b"|");
    hasher.update(b"OPERATOR_REPORTED");
    hasher.update(b"|");
    hasher.update(RUN_LEVEL_TOOL.as_bytes());

    let digest = hasher.finalize();
    let short_hex = hex::encode(&digest[..4]).to_ascii_uppercase();
    format!("FM-{short_hex}")
}

/// Fingerprint of the issue a note on this run belongs to: the run's own failure fingerprint,
/// or the agent's operator-reported issue when FailureMode found nothing wrong with the run.
pub fn escalation_fingerprint(analyzed: &AnalyzedRun) -> String {
    compute_issue_fingerprint(&analyzed.run, &analyzed.report)
        .unwrap_or_else(|| operator_reported_fingerprint_of(analyzed))
}

/// One operator note as shown on an Inbox issue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InboxEscalation {
    pub run_id: Uuid,
    pub note: Option<String>,
    pub actor: String,
    pub created_at: DateTime<Utc>,
    pub user_id: String,
    pub run_verdict: VerdictStatus,
    /// Whether Engineering was alerted when this note was sent. Present on the first note of
    /// a run, which is the one that raises the alert.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notification: Option<NotificationOutcome>,
}

impl From<&EscalationRecord> for InboxEscalation {
    fn from(record: &EscalationRecord) -> Self {
        Self {
            run_id: record.run_id,
            note: record.note.clone(),
            actor: record.actor.clone(),
            created_at: record.created_at,
            user_id: record.user_id.clone(),
            run_verdict: record.verdict_status,
            notification: None,
        }
    }
}

/// A suggested bucket: issues with the same failure on the same tool, seen on more than one agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SimilarGroup {
    pub key: String,
    pub failure_code: Option<FailureCode>,
    pub offending_tool: String,
    pub label: String,
    pub fingerprints: Vec<String>,
    pub agents: Vec<String>,
    pub departments: Vec<String>,
    pub total_occurrences: u64,
    pub open_count: usize,
}

/// Everything the engineering Inbox shows.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InboxView {
    pub issues: Vec<TrackedIssue>,
    /// Operator notes keyed by issue fingerprint, newest first.
    pub escalations: BTreeMap<String, Vec<InboxEscalation>>,
    /// Fingerprints of issues a person is waiting on.
    pub needs_attention: Vec<String>,
    pub similar_groups: Vec<SimilarGroup>,
}

impl InboxView {
    /// Notes left on one issue, newest first.
    pub fn escalations_for(&self, fingerprint: &str) -> &[InboxEscalation] {
        self.escalations
            .get(fingerprint)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    /// The suggested group that contains this issue, if any.
    pub fn group_for(&self, fingerprint: &str) -> Option<&SimilarGroup> {
        self.similar_groups
            .iter()
            .find(|g| g.fingerprints.iter().any(|fp| fp == fingerprint))
    }

    /// Fingerprints of the other issues in this issue's suggested group.
    pub fn similar_fingerprints(&self, fingerprint: &str) -> Vec<String> {
        self.group_for(fingerprint)
            .map(|g| {
                g.fingerprints
                    .iter()
                    .filter(|fp| fp.as_str() != fingerprint)
                    .cloned()
                    .collect()
            })
            .unwrap_or_default()
    }
}

/// Builds the Inbox for one department, or for every department when `department_scope` is `None`.
pub async fn build_inbox(
    store: &dyn Store,
    department_scope: Option<&str>,
) -> Result<InboxView, StoreError> {
    let issues = store.list_issues(department_scope).await?;
    let records = store
        .list_escalations(department_scope, ESCALATION_SCAN_LIMIT)
        .await?;

    let mut outcomes = load_notification_outcomes(store, department_scope).await?;
    let mut first_note_at: HashMap<Uuid, DateTime<Utc>> = HashMap::new();
    for record in &records {
        first_note_at
            .entry(record.run_id)
            .and_modify(|at| *at = (*at).min(record.created_at))
            .or_insert(record.created_at);
    }

    let mut fingerprint_by_run: HashMap<Uuid, Option<String>> = HashMap::new();
    let mut escalations: BTreeMap<String, Vec<InboxEscalation>> = BTreeMap::new();

    for record in &records {
        let fingerprint = match fingerprint_by_run.get(&record.run_id) {
            Some(cached) => cached.clone(),
            None => {
                let resolved = store
                    .get_analyzed_run(record.run_id, department_scope)
                    .await?
                    .map(|analyzed| escalation_fingerprint(&analyzed));
                fingerprint_by_run.insert(record.run_id, resolved.clone());
                resolved
            }
        };
        if let Some(fingerprint) = fingerprint {
            let mut note = InboxEscalation::from(record);
            if first_note_at.get(&record.run_id) == Some(&record.created_at) {
                note.notification = outcomes.remove(&record.run_id);
            }
            escalations.entry(fingerprint).or_default().push(note);
        }
    }

    let needs_attention = compute_needs_attention(&issues, &escalations);
    let similar_groups = compute_similar_groups(&issues);

    Ok(InboxView {
        issues,
        escalations,
        needs_attention,
        similar_groups,
    })
}

/// Reads back the alert outcome recorded for each escalated run. When a run has more than
/// one record, the oldest wins: it belongs to the note that raised the alert.
async fn load_notification_outcomes(
    store: &dyn Store,
    department_scope: Option<&str>,
) -> Result<HashMap<Uuid, NotificationOutcome>, StoreError> {
    let events = store
        .list_audit_events_by_action(
            ESCALATION_NOTIFIED_ACTION,
            department_scope,
            NOTIFICATION_SCAN_LIMIT,
        )
        .await?;

    let mut outcomes = HashMap::new();
    for event in events {
        let Ok(run_id) = Uuid::parse_str(&event.resource_id) else {
            continue;
        };
        let Some(outcome) = event
            .details
            .get("notification")
            .cloned()
            .and_then(|value| serde_json::from_value::<NotificationOutcome>(value).ok())
        else {
            continue;
        };
        outcomes.insert(run_id, outcome);
    }
    Ok(outcomes)
}

/// Open issues with at least one note, plus resolved issues with a note newer than the
/// resolution. Ignored issues are never raised again.
pub fn compute_needs_attention(
    issues: &[TrackedIssue],
    escalations: &BTreeMap<String, Vec<InboxEscalation>>,
) -> Vec<String> {
    issues
        .iter()
        .filter(|issue| {
            let Some(notes) = escalations.get(&issue.fingerprint) else {
                return false;
            };
            if notes.is_empty() {
                return false;
            }
            match issue.status {
                IssueStatus::Open => true,
                IssueStatus::Resolved => match issue.resolved_at {
                    Some(resolved_at) => notes.iter().any(|n| n.created_at > resolved_at),
                    None => true,
                },
                IssueStatus::Ignored => false,
            }
        })
        .map(|issue| issue.fingerprint.clone())
        .collect()
}

/// Groups issues that share a failure code and offending tool across at least two agents.
///
/// Issues with no failure code, no single offending tool, or that were reported by a person on
/// a healthy run are left out: they share too little to suggest they are the same problem.
pub fn compute_similar_groups(issues: &[TrackedIssue]) -> Vec<SimilarGroup> {
    let mut buckets: BTreeMap<String, Vec<&TrackedIssue>> = BTreeMap::new();

    for issue in issues {
        let Some(code) = issue.primary_failure_code else {
            continue;
        };
        let tool = issue.offending_tool.trim().to_ascii_lowercase();
        if tool.is_empty() || tool == RUN_LEVEL_TOOL || tool == OPERATOR_REPORTED_TOOL {
            continue;
        }
        buckets
            .entry(format!("{}|{tool}", code.as_str()))
            .or_default()
            .push(issue);
    }

    let mut groups: Vec<SimilarGroup> = buckets
        .into_iter()
        .filter_map(|(key, members)| {
            let owners: BTreeSet<(&str, &str)> = members
                .iter()
                .map(|i| (i.department_id.as_str(), i.agent_id.as_str()))
                .collect();
            if members.len() < 2 || owners.len() < 2 {
                return None;
            }

            let code = members[0].primary_failure_code?;
            let offending_tool = members[0].offending_tool.trim().to_string();
            let agents: BTreeSet<String> = members.iter().map(|i| i.agent_id.clone()).collect();
            let departments: BTreeSet<String> =
                members.iter().map(|i| i.department_id.clone()).collect();

            Some(SimilarGroup {
                key,
                failure_code: Some(code),
                label: format!("{} on {offending_tool}", code.operator_label()),
                offending_tool,
                fingerprints: members.iter().map(|i| i.fingerprint.clone()).collect(),
                agents: agents.into_iter().collect(),
                departments: departments.into_iter().collect(),
                total_occurrences: members.iter().map(|i| i.occurrence_count).sum(),
                open_count: members
                    .iter()
                    .filter(|i| i.status == IssueStatus::Open)
                    .count(),
            })
        })
        .collect();

    groups.sort_by(|a, b| {
        b.open_count
            .cmp(&a.open_count)
            .then(b.total_occurrences.cmp(&a.total_occurrences))
            .then(a.key.cmp(&b.key))
    });
    groups
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;
    use fm_core::Severity;

    fn issue(
        fingerprint: &str,
        department: &str,
        agent: &str,
        code: Option<FailureCode>,
        tool: &str,
        occurrences: u64,
        status: IssueStatus,
    ) -> TrackedIssue {
        let now = Utc::now();
        TrackedIssue {
            fingerprint: fingerprint.to_string(),
            department_id: department.to_string(),
            agent_id: agent.to_string(),
            primary_failure_code: code,
            offending_tool: tool.to_string(),
            occurrence_count: occurrences,
            highest_severity: Severity::High,
            latest_status: VerdictStatus::SilentFailure,
            status,
            resolution_note: None,
            resolved_at: None,
            triage_classification: None,
            triage_note: None,
            draft_pr_url: None,
            first_seen: now,
            last_seen: now,
            affected_users: vec!["alex".to_string()],
            affected_hosts: vec!["host-1".to_string()],
            latest_run_id: Uuid::new_v4(),
            operator_summary: "summary".to_string(),
        }
    }

    fn note(created_at: DateTime<Utc>) -> InboxEscalation {
        InboxEscalation {
            run_id: Uuid::new_v4(),
            note: Some("expected about 900".to_string()),
            actor: "alex".to_string(),
            created_at,
            user_id: "alex".to_string(),
            run_verdict: VerdictStatus::SilentFailure,
            notification: None,
        }
    }

    #[test]
    fn operator_reported_fingerprint_is_stable_and_scoped_to_the_agent() {
        let a = operator_reported_fingerprint("Sales", " lead-agent ");
        let b = operator_reported_fingerprint("sales", "lead-agent");
        let other = operator_reported_fingerprint("sales", "billing-agent");

        assert_eq!(a, b);
        assert_ne!(a, other);
        assert!(a.starts_with("FM-"));
        assert_eq!(a.len(), 11);
    }

    #[test]
    fn same_failure_on_the_same_tool_across_agents_forms_one_group() {
        let issues = vec![
            issue(
                "FM-00000001",
                "sales",
                "lead-agent",
                Some(FailureCode::SwallowedToolError),
                "crm.search_leads",
                4,
                IssueStatus::Open,
            ),
            issue(
                "FM-00000002",
                "ops",
                "renewal-agent",
                Some(FailureCode::SwallowedToolError),
                " CRM.search_leads ",
                3,
                IssueStatus::Resolved,
            ),
            issue(
                "FM-00000003",
                "sales",
                "lead-agent",
                Some(FailureCode::SilentPaginationTruncation),
                "crm.search_leads",
                9,
                IssueStatus::Open,
            ),
        ];

        let groups = compute_similar_groups(&issues);

        assert_eq!(groups.len(), 1);
        let group = &groups[0];
        assert_eq!(group.key, "SWALLOWED_TOOL_ERROR|crm.search_leads");
        assert_eq!(group.failure_code, Some(FailureCode::SwallowedToolError));
        assert_eq!(group.label, "Hidden tool error on crm.search_leads");
        assert_eq!(group.fingerprints, vec!["FM-00000001", "FM-00000002"]);
        assert_eq!(group.agents, vec!["lead-agent", "renewal-agent"]);
        assert_eq!(group.departments, vec!["ops", "sales"]);
        assert_eq!(group.total_occurrences, 7);
        assert_eq!(group.open_count, 1);
    }

    #[test]
    fn weak_matches_are_not_grouped() {
        let issues = vec![
            // Same agent twice is one owner, not a cross-agent repeat.
            issue(
                "FM-00000001",
                "sales",
                "lead-agent",
                Some(FailureCode::ZeroResultAnomaly),
                "crm.search",
                1,
                IssueStatus::Open,
            ),
            issue(
                "FM-00000002",
                "sales",
                "lead-agent",
                Some(FailureCode::ZeroResultAnomaly),
                "crm.search",
                1,
                IssueStatus::Open,
            ),
            // No single offending tool.
            issue(
                "FM-00000003",
                "sales",
                "a",
                Some(FailureCode::BaselineVolumeDrop),
                "run_level",
                1,
                IssueStatus::Open,
            ),
            issue(
                "FM-00000004",
                "sales",
                "b",
                Some(FailureCode::BaselineVolumeDrop),
                "run_level",
                1,
                IssueStatus::Open,
            ),
            // Reported by a person on healthy runs.
            issue(
                "FM-00000005",
                "sales",
                "a",
                None,
                OPERATOR_REPORTED_TOOL,
                1,
                IssueStatus::Open,
            ),
            issue(
                "FM-00000006",
                "sales",
                "b",
                None,
                OPERATOR_REPORTED_TOOL,
                1,
                IssueStatus::Open,
            ),
        ];

        assert!(compute_similar_groups(&issues).is_empty());
    }

    #[test]
    fn groups_with_more_open_issues_come_first() {
        let issues = vec![
            issue(
                "FM-00000001",
                "sales",
                "a",
                Some(FailureCode::SwallowedToolError),
                "billing.fetch",
                50,
                IssueStatus::Resolved,
            ),
            issue(
                "FM-00000002",
                "sales",
                "b",
                Some(FailureCode::SwallowedToolError),
                "billing.fetch",
                50,
                IssueStatus::Resolved,
            ),
            issue(
                "FM-00000003",
                "sales",
                "a",
                Some(FailureCode::SilentPaginationTruncation),
                "crm.list",
                1,
                IssueStatus::Open,
            ),
            issue(
                "FM-00000004",
                "sales",
                "b",
                Some(FailureCode::SilentPaginationTruncation),
                "crm.list",
                1,
                IssueStatus::Open,
            ),
        ];

        let groups = compute_similar_groups(&issues);

        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].offending_tool, "crm.list");
        assert_eq!(groups[1].offending_tool, "billing.fetch");
    }

    #[test]
    fn needs_attention_follows_issue_lifecycle() {
        let now = Utc::now();
        let open = issue(
            "FM-0000000A",
            "sales",
            "a",
            Some(FailureCode::SwallowedToolError),
            "t",
            1,
            IssueStatus::Open,
        );
        let open_without_notes = issue(
            "FM-0000000B",
            "sales",
            "b",
            Some(FailureCode::SwallowedToolError),
            "t",
            1,
            IssueStatus::Open,
        );
        let mut resolved_then_reported = issue(
            "FM-0000000C",
            "sales",
            "c",
            Some(FailureCode::SwallowedToolError),
            "t",
            1,
            IssueStatus::Resolved,
        );
        resolved_then_reported.resolved_at = Some(now - Duration::hours(2));
        let mut resolved_after_report = issue(
            "FM-0000000D",
            "sales",
            "d",
            Some(FailureCode::SwallowedToolError),
            "t",
            1,
            IssueStatus::Resolved,
        );
        resolved_after_report.resolved_at = Some(now);
        let ignored = issue(
            "FM-0000000E",
            "sales",
            "e",
            Some(FailureCode::SwallowedToolError),
            "t",
            1,
            IssueStatus::Ignored,
        );

        let mut escalations = BTreeMap::new();
        for fp in ["FM-0000000A", "FM-0000000C", "FM-0000000D", "FM-0000000E"] {
            escalations.insert(fp.to_string(), vec![note(now - Duration::hours(1))]);
        }

        let issues = vec![
            open,
            open_without_notes,
            resolved_then_reported,
            resolved_after_report,
            ignored,
        ];

        assert_eq!(
            compute_needs_attention(&issues, &escalations),
            vec!["FM-0000000A", "FM-0000000C"]
        );
    }
}
