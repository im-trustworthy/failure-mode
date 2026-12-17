//! Native Linear GraphQL integration for FailureMode.
//!
//! Security boundary: only ever sends scrubbed `TrackedIssue` metadata (fingerprint,
//! failure code, offending tool, blast radius, and plain-English summary) to Linear —
//! never raw unredacted traces or secrets.

use anyhow::{bail, Context, Result};
use fm_core::{Severity, TrackedIssue};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

const LINEAR_GRAPHQL_ENDPOINT: &str = "https://api.linear.app/graphql";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LinearTeamSummary {
    pub id: String,
    pub key: String,
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LinearConnectionTest {
    pub connected: bool,
    pub viewer_name: String,
    pub teams: Vec<LinearTeamSummary>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LinearCreatedIssue {
    pub id: String,
    pub identifier: String,
    pub url: String,
    pub title: String,
}

/// Verifies a Linear API key and returns the authenticated viewer + available teams
/// so users can pick a team effortlessly in the Settings UI.
pub async fn test_linear_connection(
    client: &reqwest::Client,
    api_key: &str,
    endpoint_override: Option<&str>,
) -> Result<LinearConnectionTest> {
    let endpoint = endpoint_override.unwrap_or(LINEAR_GRAPHQL_ENDPOINT);
    let query = r#"query { viewer { name email } teams { nodes { id key name } } }"#;

    let resp = client
        .post(endpoint)
        .header("Authorization", api_key.trim())
        .json(&json!({ "query": query }))
        .send()
        .await
        .context("failed connecting to Linear GraphQL API")?;

    let status = resp.status();
    let body: Value = resp
        .json()
        .await
        .context("invalid JSON response from Linear API")?;

    if !status.is_success() || body.get("errors").is_some() {
        let msg = body
            .get("errors")
            .and_then(|e| e.as_array())
            .and_then(|a| a.first())
            .and_then(|e| e.get("message"))
            .and_then(Value::as_str)
            .unwrap_or("Linear API rejected credentials");
        bail!("Linear API error ({status}): {msg}");
    }

    let viewer_name = body["data"]["viewer"]["name"]
        .as_str()
        .or_else(|| body["data"]["viewer"]["email"].as_str())
        .unwrap_or("Linear User")
        .to_string();

    let teams = body["data"]["teams"]["nodes"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|t| {
                    Some(LinearTeamSummary {
                        id: t.get("id")?.as_str()?.to_string(),
                        key: t.get("key")?.as_str()?.to_string(),
                        name: t.get("name")?.as_str()?.to_string(),
                    })
                })
                .collect()
        })
        .unwrap_or_default();

    Ok(LinearConnectionTest {
        connected: true,
        viewer_name,
        teams,
    })
}

/// What a person wrote when they sent a run to Engineering. Both fields are untrusted text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LinearEscalation<'a> {
    pub note: Option<&'a str>,
    pub sent_by: Option<&'a str>,
}

/// Creates a Linear issue from a deduplicated, redacted [`TrackedIssue`].
pub async fn create_linear_issue(
    client: &reqwest::Client,
    api_key: &str,
    team_id: &str,
    project_id: Option<&str>,
    issue: &TrackedIssue,
    dashboard_url: Option<&str>,
    endpoint_override: Option<&str>,
) -> Result<LinearCreatedIssue> {
    submit_linear_issue(
        client,
        api_key,
        team_id,
        project_id,
        issue,
        None,
        dashboard_url,
        endpoint_override,
    )
    .await
}

/// Creates a Linear issue for a run a person sent to Engineering. The title says a person
/// sent it, and the description carries their note in a code block so Linear shows it as
/// written instead of rendering it.
#[allow(clippy::too_many_arguments)]
pub async fn create_linear_escalation_issue(
    client: &reqwest::Client,
    api_key: &str,
    team_id: &str,
    project_id: Option<&str>,
    issue: &TrackedIssue,
    escalation: LinearEscalation<'_>,
    dashboard_url: Option<&str>,
    endpoint_override: Option<&str>,
) -> Result<LinearCreatedIssue> {
    submit_linear_issue(
        client,
        api_key,
        team_id,
        project_id,
        issue,
        Some(escalation),
        dashboard_url,
        endpoint_override,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn submit_linear_issue(
    client: &reqwest::Client,
    api_key: &str,
    team_id: &str,
    project_id: Option<&str>,
    issue: &TrackedIssue,
    escalation: Option<LinearEscalation<'_>>,
    dashboard_url: Option<&str>,
    endpoint_override: Option<&str>,
) -> Result<LinearCreatedIssue> {
    let endpoint = endpoint_override.unwrap_or(LINEAR_GRAPHQL_ENDPOINT);
    let code_label = issue
        .primary_failure_code
        .map(|c| c.as_str())
        .unwrap_or("SILENT_FAILURE");

    let title = match escalation {
        Some(_) => format!(
            "[{}] Sent to Engineering by a person: {} ({})",
            issue.fingerprint, issue.agent_id, code_label
        ),
        None => format!(
            "[{}] {} — {} ({})",
            issue.fingerprint, issue.agent_id, code_label, issue.offending_tool
        ),
    };

    let priority: u8 = match issue.highest_severity {
        Severity::Critical => 1, // Urgent
        Severity::High => 2,
        Severity::Medium => 3,
        Severity::Low | Severity::Info => 4,
    };

    let run_link = dashboard_url
        .map(|base| format!("{}/?run={}", base.trim_end_matches('/'), issue.latest_run_id))
        .unwrap_or_else(|| format!("Run ID: `{}`", issue.latest_run_id));

    let escalation_section = escalation.map(render_escalation_section).unwrap_or_default();

    let description = format!(
        "## FailureMode Silent-Failure Incident `{fp}`\n\n\
         {escalation_section}\
         - **Department:** `{dept}`\n\
         - **Agent:** `{agent}`\n\
         - **Primary Code:** `{code}`\n\
         - **Offending Tool:** `{tool}`\n\
         - **Occurrences:** {occ} (affected users: {users}, hosts: {hosts})\n\
         - **Latest Run:** {run_link}\n\n\
         ### Plain-English Summary\n\
         {summary}\n\n\
         _Generated automatically from redacted FailureMode evidence (zero raw secrets)._",
        fp = issue.fingerprint,
        dept = issue.department_id,
        agent = issue.agent_id,
        code = code_label,
        tool = issue.offending_tool,
        occ = issue.occurrence_count,
        users = issue.affected_users.len(),
        hosts = issue.affected_hosts.len(),
        summary = issue.operator_summary,
    );

    let mut input = json!({
        "teamId": team_id.trim(),
        "title": title,
        "description": description,
        "priority": priority,
    });
    if let Some(pid) = project_id.map(str::trim).filter(|s| !s.is_empty()) {
        input["projectId"] = Value::String(pid.to_string());
    }

    let mutation = r#"
        mutation IssueCreate($input: IssueCreateInput!) {
            issueCreate(input: $input) {
                success
                issue { id identifier url title }
            }
        }
    "#;

    let resp = client
        .post(endpoint)
        .header("Authorization", api_key.trim())
        .json(&json!({
            "query": mutation,
            "variables": { "input": input }
        }))
        .send()
        .await
        .context("failed calling Linear issueCreate mutation")?;

    let status = resp.status();
    let body: Value = resp
        .json()
        .await
        .context("invalid JSON response from Linear issueCreate")?;

    if !status.is_success() || body.get("errors").is_some() {
        let msg = body
            .get("errors")
            .and_then(|e| e.as_array())
            .and_then(|a| a.first())
            .and_then(|e| e.get("message"))
            .and_then(Value::as_str)
            .unwrap_or("Linear issueCreate failed");
        bail!("Linear API error ({status}): {msg}");
    }

    let created = &body["data"]["issueCreate"]["issue"];
    Ok(LinearCreatedIssue {
        id: created["id"].as_str().unwrap_or("").to_string(),
        identifier: created["identifier"].as_str().unwrap_or("").to_string(),
        url: created["url"].as_str().unwrap_or("").to_string(),
        title: created["title"].as_str().unwrap_or(&title).to_string(),
    })
}

/// The "a person sent this" part of a Linear description. The note and the name are placed
/// in code blocks, with backticks replaced, so nothing a person typed is rendered as Markdown.
fn render_escalation_section(escalation: LinearEscalation<'_>) -> String {
    let plain = |text: &str| text.replace('`', "'");
    let mut section = String::from("### A person sent this run to Engineering\n");
    if let Some(name) = escalation.sent_by.map(str::trim).filter(|s| !s.is_empty()) {
        section.push_str(&format!("- **Sent by:** `{}`\n", plain(name)));
    }
    match escalation.note.map(str::trim).filter(|s| !s.is_empty()) {
        Some(note) => {
            let shortened: String = note.chars().take(1500).collect();
            section.push_str(&format!("\nTheir note:\n\n```\n{}\n```\n\n", plain(&shortened)));
        }
        None => section.push_str("- **Their note:** none given\n\n"),
    }
    section
}
