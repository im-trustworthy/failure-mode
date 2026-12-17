//! Admin-taught scrub rules. The example used to build a rule is not stored.

use axum::extract::{Path, State};
use axum::Json;
use fm_core::{PublicScrubRule, ScrubRule};
use fm_redact::derive_scrub_rule;
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;

use crate::auth::AuthContext;
use crate::error::ApiError;
use crate::state::AppState;

const MAX_SCRUB_RULES: usize = 50;

#[derive(Debug, Deserialize)]
pub struct ScrubRuleRequest {
    pub label: String,
    /// `field_name`, `secret_example`, `phrase`, or `auto`.
    #[serde(default = "default_kind")]
    pub kind: String,
    pub example: String,
}

fn default_kind() -> String {
    "auto".to_string()
}

pub async fn list_scrub_rules(
    State(state): State<AppState>,
    auth: AuthContext,
) -> Result<Json<Vec<PublicScrubRule>>, ApiError> {
    auth.require_scope(fm_core::RoleScope::Admin)?;
    let cfg = state.store.get_integration_settings().await?;
    Ok(Json(
        cfg.scrub_rules.iter().map(ScrubRule::to_public).collect(),
    ))
}

pub async fn preview_scrub_rule(
    State(state): State<AppState>,
    auth: AuthContext,
    Json(req): Json<ScrubRuleRequest>,
) -> Result<Json<PublicScrubRule>, ApiError> {
    auth.require_scope(fm_core::RoleScope::Admin)?;
    let _ = state;
    let rule = derive_scrub_rule(&req.label, &req.kind, &req.example)
        .map_err(|err| ApiError::BadRequest(err.to_string()))?;
    Ok(Json(rule.to_public()))
}

pub async fn create_scrub_rule(
    State(state): State<AppState>,
    auth: AuthContext,
    Json(req): Json<ScrubRuleRequest>,
) -> Result<Json<PublicScrubRule>, ApiError> {
    auth.require_scope(fm_core::RoleScope::Admin)?;
    auth.require_hub_wide("company scrub rules")?;
    let mut rule = derive_scrub_rule(&req.label, &req.kind, &req.example)
        .map_err(|err| ApiError::BadRequest(err.to_string()))?;
    rule.id = Uuid::new_v4().simple().to_string();

    let mut cfg = state.store.get_integration_settings().await?;
    if cfg.scrub_rules.len() >= MAX_SCRUB_RULES {
        return Err(ApiError::BadRequest(format!(
            "At most {MAX_SCRUB_RULES} custom scrub rules can be saved."
        )));
    }
    cfg.scrub_rules.push(rule.clone());
    state.store.save_integration_settings(&cfg).await?;
    state.redactor.apply_admin_rules(&cfg.scrub_rules);

    state
        .store
        .append_audit_event(
            &auth.actor,
            auth.department_scope.as_deref(),
            "scrub_rule.created",
            "scrub_rule",
            &rule.id,
            json!({
                "label": rule.label,
                "kind": rule.kind,
            }),
        )
        .await?;

    Ok(Json(rule.to_public()))
}

pub async fn delete_scrub_rule(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(id): Path<String>,
) -> Result<Json<Vec<PublicScrubRule>>, ApiError> {
    auth.require_scope(fm_core::RoleScope::Admin)?;
    auth.require_hub_wide("company scrub rules")?;
    let mut cfg = state.store.get_integration_settings().await?;
    let before = cfg.scrub_rules.len();
    cfg.scrub_rules.retain(|rule| rule.id != id);
    if cfg.scrub_rules.len() == before {
        return Err(ApiError::NotFound(format!("scrub rule '{id}' not found")));
    }
    state.store.save_integration_settings(&cfg).await?;
    state.redactor.apply_admin_rules(&cfg.scrub_rules);

    state
        .store
        .append_audit_event(
            &auth.actor,
            auth.department_scope.as_deref(),
            "scrub_rule.deleted",
            "scrub_rule",
            &id,
            json!({ "id": id }),
        )
        .await?;

    Ok(Json(
        cfg.scrub_rules.iter().map(ScrubRule::to_public).collect(),
    ))
}
