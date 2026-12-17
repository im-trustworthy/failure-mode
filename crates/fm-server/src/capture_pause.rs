//! The pause switch as the companion sees it.
//!
//! `failuremode pause` writes `paused.json`. The companion reads that same file every time a
//! run arrives, so pausing from the command line and pausing from the dashboard are one
//! switch: each sees what the other did. While capture is paused the companion still answers
//! every sender with its usual success status, stores nothing, and adds each run it turned
//! away to the tally kept beside the pause file.
//!
//! The hub (`failuremode server`) has no pause switch and ignores the file.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use axum::extract::State;
use axum::Json;
use chrono::{DateTime, Utc};
use fm_core::RoleScope;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::task::JoinHandle;

use crate::auth::AuthContext;
use crate::error::ApiError;
use crate::lifecycle::{self, pause, pause::PauseReading};
use crate::state::AppState;

/// The audit action written when capture is paused, or the end of a pause is changed.
pub const CAPTURE_PAUSED_ACTION: &str = "capture.paused";
/// The audit action written when capture is turned back on, or a timed pause runs out.
pub const CAPTURE_RESUMED_ACTION: &str = "capture.resumed";

/// How often the companion looks for a pause made or ended from the command line.
const WATCH_EVERY: Duration = Duration::from_secs(2);
/// The longest pause the API accepts, in minutes. The command line has the same limit.
const MAX_PAUSE_MINUTES: u64 = 366 * 24 * 60;
/// The longest reason kept with a pause.
const MAX_REASON_CHARS: usize = 200;

const HUB_HAS_NO_PAUSE: &str =
    "Pausing is only available on the local companion; a team hub records what its companions send.";

/// What the companion last knew about the switch, so a change made somewhere else can be
/// told apart from one it made itself and written to the audit log exactly once.
#[derive(Debug, Default)]
struct LastSeen {
    reading: Option<PauseReading>,
    not_recorded: u64,
}

/// The pause switch held in [`AppState`].
#[derive(Clone, Default)]
pub struct CapturePause {
    /// `paused.json`. `None` on a hub, and in a test that has no data folder.
    file: Option<PathBuf>,
    seen: Arc<tokio::sync::Mutex<LastSeen>>,
}

impl CapturePause {
    /// No pause switch: nothing is ever paused. This is what a hub uses.
    pub fn unavailable() -> Self {
        Self::default()
    }

    /// The switch kept in `pause_file`.
    pub fn at(pause_file: impl Into<PathBuf>) -> Self {
        let file: PathBuf = pause_file.into();
        let seen = LastSeen {
            reading: Some(pause::read_pause(&file, Utc::now())),
            not_recorded: pause::not_recorded_count(&file),
        };
        Self {
            file: Some(file),
            seen: Arc::new(tokio::sync::Mutex::new(seen)),
        }
    }

    pub fn file(&self) -> Option<&Path> {
        self.file.as_deref()
    }

    pub fn available(&self) -> bool {
        self.file.is_some()
    }

    pub fn reading(&self, now: DateTime<Utc>) -> PauseReading {
        match &self.file {
            Some(file) => pause::read_pause(file, now),
            None => PauseReading::NotPaused,
        }
    }

    pub fn is_paused(&self) -> bool {
        self.reading(Utc::now()).is_paused()
    }

    /// Called with the number of runs in a request that is about to be stored. Returns
    /// `true`, after adding them to the tally, when capture is paused and the request must
    /// be answered without storing anything.
    pub fn turns_away(&self, runs: usize) -> bool {
        let Some(file) = &self.file else {
            return false;
        };
        if !pause::is_paused(file) {
            return false;
        }
        pause::note_not_recorded(file, runs as u64);
        true
    }

    /// How many runs have arrived during the current pause and were not recorded.
    pub fn not_recorded(&self) -> u64 {
        match &self.file {
            Some(file) if pause::is_paused(file) => pause::not_recorded_count(file),
            _ => 0,
        }
    }

    /// The answer to `GET /v1/capture`.
    pub fn view(&self, now: DateTime<Utc>) -> CaptureView {
        let Some(file) = &self.file else {
            return CaptureView::unavailable();
        };
        let mut view = CaptureView {
            available: true,
            paused: false,
            paused_at: None,
            until: None,
            reason: None,
            not_recorded_while_paused: 0,
        };
        match pause::read_pause(file, now) {
            PauseReading::NotPaused => {}
            PauseReading::Paused(state) => {
                view.paused = true;
                view.paused_at = Some(state.paused_at);
                view.until = state.until;
                view.reason = state.reason;
                view.not_recorded_while_paused = pause::not_recorded_count(file);
            }
            PauseReading::Unreadable(_) => {
                view.paused = true;
                view.reason = Some(
                    "The pause file cannot be read, so nothing is recorded, to be safe. Resume to turn capture back on."
                        .to_string(),
                );
                view.not_recorded_while_paused = pause::not_recorded_count(file);
            }
        }
        view
    }
}

/// The state of the pause switch, as `GET /v1/capture` and the two `POST`s return it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaptureView {
    /// False on a hub, which has no pause switch.
    pub available: bool,
    pub paused: bool,
    pub paused_at: Option<DateTime<Utc>>,
    /// When capture turns itself back on. `null` while paused means "until resumed".
    pub until: Option<DateTime<Utc>>,
    pub reason: Option<String>,
    /// Runs that arrived during this pause and were not recorded. The answer to a resume
    /// carries the final number for the pause that just ended.
    pub not_recorded_while_paused: u64,
}

impl CaptureView {
    fn unavailable() -> Self {
        Self {
            available: false,
            paused: false,
            paused_at: None,
            until: None,
            reason: None,
            not_recorded_while_paused: 0,
        }
    }
}

/// `GET /v1/capture`: is capture paused, until when, and how much was not recorded.
pub async fn get_capture(
    State(state): State<AppState>,
    auth: AuthContext,
) -> Result<Json<CaptureView>, ApiError> {
    auth.require_scope(RoleScope::Operator)?;
    // Whenever someone looks, a change made from the command line is written down first.
    notice_change_made_elsewhere(&state).await;
    Ok(Json(state.capture_pause.view(Utc::now())))
}

/// Reads `{"for_minutes": 30, "reason": "..."}`. An empty body means "until resumed".
fn read_pause_request(body: &[u8]) -> Result<(Option<chrono::Duration>, Option<String>), ApiError> {
    let text = std::str::from_utf8(body).unwrap_or("").trim();
    if text.is_empty() {
        return Ok((None, None));
    }
    let value: serde_json::Value = serde_json::from_str(text).map_err(|_| {
        ApiError::BadRequest(
            "The request must be JSON like {\"for_minutes\": 30} or {\"for_minutes\": null}."
                .to_string(),
        )
    })?;
    let length = match value.get("for_minutes") {
        None | Some(serde_json::Value::Null) => None,
        Some(minutes) => {
            let minutes = minutes
                .as_u64()
                .filter(|m| (1..=MAX_PAUSE_MINUTES).contains(m))
                .ok_or_else(|| {
                    ApiError::BadRequest(
                        "for_minutes must be a whole number of minutes from 1 to 527040 (one year), or null to pause until resumed."
                            .to_string(),
                    )
                })?;
            Some(chrono::Duration::minutes(minutes as i64))
        }
    };
    let reason = match value.get("reason") {
        None | Some(serde_json::Value::Null) => None,
        Some(serde_json::Value::String(reason)) => Some(reason.clone()),
        Some(_) => {
            return Err(ApiError::BadRequest(
                "reason must be a short piece of text.".to_string(),
            ))
        }
    };
    Ok((length, reason))
}

/// `POST /v1/capture/pause`: stop recording, for a number of minutes or until resumed.
pub async fn pause_capture_route(
    State(state): State<AppState>,
    auth: AuthContext,
    body: axum::body::Bytes,
) -> Result<Json<CaptureView>, ApiError> {
    auth.require_scope(RoleScope::Operator)?;
    let Some(file) = state.capture_pause.file() else {
        return Err(ApiError::Conflict(HUB_HAS_NO_PAUSE.to_string()));
    };
    let (length, reason) = read_pause_request(&body)?;
    let reason = reason
        .map(|r| state.redactor.scrub_str(r.trim()).0)
        .map(|r| r.chars().take(MAX_REASON_CHARS).collect::<String>())
        .filter(|r| !r.is_empty());

    notice_change_made_elsewhere(&state).await;
    let mut seen = state.capture_pause.seen.lock().await;
    let now = Utc::now();
    let outcome = lifecycle::pause_capture(file, length, reason, now)
        .map_err(|err| ApiError::Internal(format!("Capture could not be paused: {err:#}")))?;
    if outcome.changed {
        let _ = state
            .audit_event(
                &auth.actor,
                Some(&state.default_department),
                CAPTURE_PAUSED_ACTION,
                "capture",
                "companion",
                json!({
                    "paused_at": outcome.paused_at,
                    "until": outcome.until,
                    "reason": outcome.reason,
                    "was_already_paused": outcome.was_already_paused,
                    "changed_from": "dashboard",
                }),
            )
            .await;
    }
    seen.reading = Some(pause::read_pause(file, now));
    seen.not_recorded = pause::not_recorded_count(file);
    Ok(Json(state.capture_pause.view(now)))
}

/// `POST /v1/capture/resume`: record again. The answer says how many runs were not
/// recorded during the pause that just ended.
pub async fn resume_capture_route(
    State(state): State<AppState>,
    auth: AuthContext,
) -> Result<Json<CaptureView>, ApiError> {
    auth.require_scope(RoleScope::Operator)?;
    let Some(file) = state.capture_pause.file() else {
        return Err(ApiError::Conflict(HUB_HAS_NO_PAUSE.to_string()));
    };

    notice_change_made_elsewhere(&state).await;
    let mut seen = state.capture_pause.seen.lock().await;
    let now = Utc::now();
    let outcome = lifecycle::resume_capture(file, now)
        .map_err(|err| ApiError::Internal(format!("Capture could not be resumed: {err:#}")))?;
    if outcome.was_paused {
        let _ = state
            .audit_event(
                &auth.actor,
                Some(&state.default_department),
                CAPTURE_RESUMED_ACTION,
                "capture",
                "companion",
                json!({
                    "paused_at": outcome.paused_at,
                    "not_recorded_while_paused": outcome.not_recorded,
                    "changed_from": "dashboard",
                }),
            )
            .await;
    }
    seen.reading = Some(PauseReading::NotPaused);
    seen.not_recorded = 0;

    let mut view = state.capture_pause.view(now);
    view.not_recorded_while_paused = outcome.not_recorded;
    Ok(Json(view))
}

/// Looks at the pause file once and writes an audit event when it changed without the
/// companion's doing: someone ran `failuremode pause` or `failuremode resume`, or a timed
/// pause ran out. Returns the action written, if any.
pub async fn notice_change_made_elsewhere(state: &AppState) -> Option<&'static str> {
    let file = state.capture_pause.file()?;
    let mut seen = state.capture_pause.seen.lock().await;
    let now = Utc::now();
    let current = pause::read_pause(file, now);
    let counted = pause::not_recorded_count(file);

    if seen.reading.as_ref() == Some(&current) {
        if current.is_paused() {
            seen.not_recorded = counted;
        }
        return None;
    }
    let was_paused = seen.reading.as_ref().is_some_and(PauseReading::is_paused);
    let last_count = seen.not_recorded.max(counted);
    seen.reading = Some(current.clone());

    let (action, details) = match &current {
        PauseReading::Paused(pause_state) => {
            seen.not_recorded = counted;
            (
                CAPTURE_PAUSED_ACTION,
                json!({
                    "paused_at": pause_state.paused_at,
                    "until": pause_state.until,
                    "reason": pause_state.reason,
                    "was_already_paused": was_paused,
                    "changed_from": "command line",
                }),
            )
        }
        PauseReading::Unreadable(_) => {
            seen.not_recorded = counted;
            (
                CAPTURE_PAUSED_ACTION,
                json!({
                    "reason": "the pause file cannot be read, so nothing is recorded",
                    "was_already_paused": was_paused,
                    "changed_from": "command line",
                }),
            )
        }
        PauseReading::NotPaused if was_paused => {
            // The file is still there when a timed pause ran out on its own.
            let ran_out = file.exists();
            if ran_out {
                pause::clear_not_recorded(file);
            }
            seen.not_recorded = 0;
            (
                CAPTURE_RESUMED_ACTION,
                json!({
                    "not_recorded_while_paused": last_count,
                    "changed_from": if ran_out { "the pause ran out" } else { "command line" },
                }),
            )
        }
        PauseReading::NotPaused => {
            seen.not_recorded = 0;
            return None;
        }
    };

    let _ = state
        .audit_event(
            "failuremode",
            Some(&state.default_department),
            action,
            "capture",
            "companion",
            details,
        )
        .await;
    Some(action)
}

/// Keeps the audit log in step with pauses made from the command line. Does nothing on a
/// hub, where there is no pause switch.
pub fn spawn_pause_watcher(state: AppState) -> Option<JoinHandle<()>> {
    if !state.capture_pause.available() {
        return None;
    }
    Some(tokio::spawn(async move {
        let mut tick = tokio::time::interval(WATCH_EVERY);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            let _ = notice_change_made_elsewhere(&state).await;
        }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pause_request_reads_minutes_null_and_an_empty_body() {
        let (length, reason) = read_pause_request(br#"{"for_minutes": 30, "reason": "demo"}"#).unwrap();
        assert_eq!(length, Some(chrono::Duration::minutes(30)));
        assert_eq!(reason.as_deref(), Some("demo"));

        assert_eq!(read_pause_request(br#"{"for_minutes": null}"#).unwrap(), (None, None));
        assert_eq!(read_pause_request(b"").unwrap(), (None, None));
        assert_eq!(read_pause_request(b"{}").unwrap(), (None, None));
    }

    #[test]
    fn a_pause_request_refuses_lengths_that_make_no_sense() {
        for body in [
            r#"{"for_minutes": 0}"#,
            r#"{"for_minutes": -5}"#,
            r#"{"for_minutes": 1.5}"#,
            r#"{"for_minutes": "30"}"#,
            r#"{"for_minutes": 999999999}"#,
            r#"{"reason": 7}"#,
            "not json",
        ] {
            assert!(
                matches!(read_pause_request(body.as_bytes()), Err(ApiError::BadRequest(_))),
                "{body} should be refused"
            );
        }
    }

    #[test]
    fn a_hub_has_no_pause_switch() {
        let off = CapturePause::unavailable();
        assert!(!off.available());
        assert!(!off.turns_away(3));
        assert_eq!(off.view(Utc::now()), CaptureView::unavailable());
    }
}
