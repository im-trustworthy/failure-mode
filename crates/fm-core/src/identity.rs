use serde::{Deserialize, Serialize};

/// How / where an agent run was executed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeploymentMode {
    #[default]
    Local,
    Cloud,
    HubSynced,
}

/// Multi-tenant / multi-agent identity attached to every run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunIdentity {
    pub department_id: String,
    pub user_id: String,
    pub host_id: String,
    pub agent_id: String,
    #[serde(default)]
    pub deployment_mode: DeploymentMode,
    #[serde(default)]
    pub agent_version: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
}

impl RunIdentity {
    pub fn local(department_id: impl Into<String>, user_id: impl Into<String>, agent_id: impl Into<String>) -> Self {
        Self {
            department_id: department_id.into(),
            user_id: user_id.into(),
            host_id: hostname_fallback(),
            agent_id: agent_id.into(),
            deployment_mode: DeploymentMode::Local,
            agent_version: None,
            model: None,
        }
    }
}

fn hostname_fallback() -> String {
    std::env::var("HOSTNAME")
        .or_else(|_| std::env::var("HOST"))
        .unwrap_or_else(|_| "localhost".to_string())
}

/// API key role scopes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoleScope {
    Ingest,
    Sync,
    Operator,
    Engineer,
    Admin,
}

impl RoleScope {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Ingest => "ingest",
            Self::Sync => "sync",
            Self::Operator => "operator",
            Self::Engineer => "engineer",
            Self::Admin => "admin",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "ingest" => Some(Self::Ingest),
            "sync" => Some(Self::Sync),
            "operator" => Some(Self::Operator),
            "engineer" => Some(Self::Engineer),
            "admin" => Some(Self::Admin),
            _ => None,
        }
    }

    /// Returns true if holding `self` grants access to an endpoint requiring `required`.
    pub fn satisfies(&self, required: RoleScope) -> bool {
        match self {
            Self::Admin => true,
            Self::Engineer => matches!(required, Self::Engineer | Self::Operator),
            other => *other == required,
        }
    }
}

impl std::fmt::Display for RoleScope {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}
