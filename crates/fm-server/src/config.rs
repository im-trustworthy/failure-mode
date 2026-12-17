use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

/// Zero-touch configuration loaded from `~/.config/failuremode/config.toml` (or `FM_CONFIG_PATH`)
/// with MDM / environment variable overrides (`FM_HUB_URL`, `FM_ENROLL_TOKEN`, `FM_DEPARTMENT_ID`).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct FileConfig {
    #[serde(default)]
    pub department_id: Option<String>,
    #[serde(default)]
    pub user_id: Option<String>,
    #[serde(default)]
    pub hub_url: Option<String>,
    #[serde(default)]
    pub enroll_token: Option<String>,
    #[serde(default)]
    pub db_path: Option<String>,
    #[serde(default)]
    pub retention_days: Option<u32>,
    #[serde(default)]
    pub max_db_mb: Option<u64>,
    #[serde(default)]
    pub ingest_queue_capacity: Option<usize>,
    #[serde(default)]
    pub otlp_async: Option<bool>,
}

impl FileConfig {
    /// Returns the default config file path (`~/.config/failuremode/config.toml`).
    pub fn default_path() -> PathBuf {
        if let Ok(explicit) = std::env::var("FM_CONFIG_PATH") {
            let trimmed = explicit.trim();
            if !trimmed.is_empty() {
                return PathBuf::from(trimmed);
            }
        }
        match std::env::var("HOME") {
            Ok(home) if !home.trim().is_empty() => {
                PathBuf::from(home.trim_end_matches('/')).join(".config/failuremode/config.toml")
            }
            _ => PathBuf::from("./.config/failuremode/config.toml"),
        }
    }

    /// Loads TOML config from `path` (returning defaults if the file does not exist)
    /// and applies MDM/environment overrides (`FM_HUB_URL`, `FM_ENROLL_TOKEN`, `FM_DEPARTMENT_ID`).
    pub fn load_with_env_overrides(path: Option<&Path>) -> Result<Self> {
        let resolved = path.map(PathBuf::from).unwrap_or_else(Self::default_path);
        let mut cfg = if resolved.exists() {
            let raw = fs::read_to_string(&resolved)
                .with_context(|| format!("failed to read config '{}'", resolved.display()))?;
            toml::from_str::<FileConfig>(&raw)
                .with_context(|| format!("invalid TOML in '{}'", resolved.display()))?
        } else {
            FileConfig::default()
        };

        if let Ok(hub) = std::env::var("FM_HUB_URL") {
            if !hub.trim().is_empty() {
                cfg.hub_url = Some(hub.trim().to_string());
            }
        }
        if let Ok(tok) = std::env::var("FM_ENROLL_TOKEN") {
            if !tok.trim().is_empty() {
                cfg.enroll_token = Some(tok.trim().to_string());
            }
        }
        if let Ok(dept) = std::env::var("FM_DEPARTMENT_ID") {
            if !dept.trim().is_empty() {
                cfg.department_id = Some(dept.trim().to_string());
            }
        }

        Ok(cfg)
    }
}
