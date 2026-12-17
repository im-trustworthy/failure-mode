//! Recording the runs that were kept because they could not be delivered.
//!
//! The hook, the wrappers and the proxy keep a run the server did not take in
//! `~/.failuremode/undelivered/` and send it again when a later run gets through. That
//! leaves a kept run waiting for the next agent session. The companion closes the gap: when
//! it starts, and then once a minute while it runs, it records whatever is waiting in the
//! data folder of its own home.
//!
//! It takes a run the same way the hook does ([`deliver_waiting_runs`]): the run is claimed
//! first, so a hook that is sending the same file at that moment and the companion never
//! both record it, and the delivery record (`hook-status.json`) is kept in step. A run the
//! database already holds is not recorded a second time. While capture is paused the files
//! are left exactly as they are.

use std::time::Duration;

use fm_capture::claude_hook::{
    deliver_waiting_runs, read_hook_status, HookPaths, WaitingRunLimits, WaitingRunPass,
};
use fm_capture::emitter::EmitFailure;
use fm_core::UnredactedRun;
use serde_json::{json, Value};
use tokio::task::JoinHandle;

use crate::error::ApiError;
use crate::pipeline;
use crate::state::{AppState, ProblemKind};

/// How often a running companion looks for kept runs after the look it takes at startup.
pub const PICKUP_INTERVAL: Duration = Duration::from_secs(60);

/// The name kept runs are recorded under in the audit log.
const PICKUP_ACTOR: &str = "system:kept-runs";

/// Records every kept run that is waiting in `paths`. Returns `None`, having touched
/// nothing, while capture is paused.
pub async fn pick_up_kept_runs(state: &AppState, paths: &HookPaths) -> Option<WaitingRunPass> {
    if state.capture_pause.is_paused() {
        return None;
    }
    // Every waiting run is tried. One that cannot be saved must not hold back the others.
    let limits = WaitingRunLimits {
        most_runs: usize::MAX,
        longest: None,
        stop_at_first_failure: false,
    };
    let pass = deliver_waiting_runs(
        paths,
        limits,
        || !state.capture_pause.is_paused(),
        |payload| record_kept_run(state, payload),
    )
    .await;

    if pass.delivered > 0 || pass.given_up > 0 || pass.failed > 0 {
        tracing::info!(
            recorded = pass.delivered,
            given_up = pass.given_up,
            still_waiting = pass.failed,
            "Picked up runs that were kept because they could not be delivered"
        );
    }
    Some(pass)
}

/// Records one kept run. `Ok` means the database holds it, whether this call put it there
/// or it was there already.
async fn record_kept_run(state: &AppState, payload: Value) -> Result<(), EmitFailure> {
    let run: UnredactedRun = serde_json::from_value(payload).map_err(|_| EmitFailure {
        reason: "the saved run is not something FailureMode can read".to_string(),
        rejected_for_good: true,
        too_large: false,
    })?;

    // A sender can keep a run the server did take, when the answer was lost on the way.
    match state.store.get_analyzed_run(run.id, None).await {
        Ok(Some(_)) => return Ok(()),
        Ok(None) => {}
        Err(err) => return Err(could_not_save(state, &err.to_string())),
    }

    match pipeline::analyze_and_store(state, run).await {
        Ok(analyzed) => {
            state.resolve_problem(ProblemKind::IngestFailed);
            let _ = state
                .audit_event(
                    PICKUP_ACTOR,
                    Some(&analyzed.run.identity.department_id),
                    "run.ingested",
                    "run",
                    &analyzed.run.id.to_string(),
                    json!({
                        "source": "kept_run",
                        "agent_id": analyzed.run.identity.agent_id,
                        "verdict_status": analyzed.report.status,
                        "secrets_scrubbed": analyzed.run.redaction_summary.secrets_scrubbed,
                        "failure_codes": analyzed.report.engineering.failure_codes,
                    }),
                )
                .await;
            Ok(())
        }
        // Someone else recorded it between the look above and the save.
        Err(ApiError::Conflict(_)) => Ok(()),
        Err(ApiError::BadRequest(_)) => Err(EmitFailure {
            reason: "FailureMode read the saved run and will not take it".to_string(),
            rejected_for_good: true,
            too_large: false,
        }),
        Err(err) => Err(could_not_save(state, &format!("{err:?}"))),
    }
}

fn could_not_save(state: &AppState, detail: &str) -> EmitFailure {
    state.report_problem(ProblemKind::IngestFailed, detail);
    EmitFailure {
        reason: "FailureMode could not save the run".to_string(),
        rejected_for_good: false,
        too_large: false,
    }
}

/// Shows runs that were lost for good in the dashboard's list of system problems.
///
/// The hook, the wrappers and the proxy count a run they had to give up on in the delivery
/// record (`hook-status.json`), with the reason. `failuremode doctor` reads that record. So
/// does this, so the same loss is also shown where people look every day. The problem stays
/// listed for seven days after the last lost run, the same time `doctor` warns about it.
pub fn show_lost_runs(state: &AppState, paths: &HookPaths) {
    let Ok(Some(status)) = read_hook_status(&paths.status_file) else {
        return;
    };
    if status.dropped_count == 0 {
        return;
    }
    let last = status.last_dropped_at.unwrap_or_else(chrono::Utc::now);
    let reason = status
        .last_dropped_reason
        .unwrap_or_else(|| "no reason was recorded".to_string());
    let detail = state.redactor.scrub_str(&format!("Most recent reason: {reason}")).0;
    state
        .problems()
        .observe(ProblemKind::RunLost, &detail, status.dropped_count, last);
}

/// Looks for kept runs now, and then every `every`, for as long as the companion runs.
pub fn spawn_kept_run_pickup(state: AppState, paths: HookPaths, every: Duration) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut timer = tokio::time::interval(every.max(Duration::from_millis(10)));
        timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            // The first tick is immediate: that is the look at startup.
            timer.tick().await;
            pick_up_kept_runs(&state, &paths).await;
            show_lost_runs(&state, &paths);
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    use chrono::Utc;
    use fm_capture::claude_hook::read_hook_status;
    use fm_capture::pause;
    use fm_core::{RunFilter, RunIdentity};
    use fm_store::{SqliteStore, Store};

    use crate::capture_pause::CapturePause;

    fn scratch_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("fm-kept-{name}-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).expect("scratch dir");
        dir
    }

    /// A companion with an empty database whose data folder is `data_dir`.
    async fn companion(data_dir: &Path) -> AppState {
        let store: Arc<dyn Store> = Arc::new(SqliteStore::connect(":memory:").await.unwrap());
        let mut state = AppState::local(store);
        state.capture_pause = CapturePause::at(pause::pause_file_in(data_dir));
        state
    }

    fn a_run(agent: &str) -> UnredactedRun {
        let mut run = UnredactedRun::new(RunIdentity::local("local", "alex", agent));
        run.final_output = json!("Done.");
        run
    }

    /// Saves a run the way a sender keeps one it could not deliver.
    fn keep(paths: &HookPaths, run: &UnredactedRun) -> PathBuf {
        fs::create_dir_all(&paths.undelivered_dir).unwrap();
        let file = paths
            .undelivered_dir
            .join(format!("20260101T000000Z-{}.json", run.id));
        fs::write(&file, serde_json::to_vec(run).unwrap()).unwrap();
        file
    }

    async fn recorded(state: &AppState) -> usize {
        state.store.list_runs(&RunFilter::default()).await.unwrap().len()
    }

    fn waiting(paths: &HookPaths) -> usize {
        fs::read_dir(&paths.undelivered_dir)
            .map(|entries| entries.filter_map(Result::ok).count())
            .unwrap_or(0)
    }

    #[tokio::test]
    async fn kept_runs_are_recorded_once_and_the_delivery_record_is_updated() {
        let dir = scratch_dir("pickup");
        let paths = HookPaths::under(&dir);
        let state = companion(&dir).await;
        let first = a_run("agent-one");
        let second = a_run("agent-two");
        keep(&paths, &first);
        keep(&paths, &second);

        let pass = pick_up_kept_runs(&state, &paths).await.expect("not paused");
        assert_eq!((pass.delivered, pass.given_up, pass.failed), (2, 0, 0));
        assert_eq!(recorded(&state).await, 2);
        assert!(state.store.get_analyzed_run(first.id, None).await.unwrap().is_some());
        assert_eq!(waiting(&paths), 0, "the kept copies are gone");

        let status = read_hook_status(&paths.status_file).unwrap().unwrap();
        assert_eq!(status.undelivered_count, 0);
        assert!(status.last_delivered_at.is_some());
        assert_eq!(status.last_error, None);

        // Looking again records nothing more.
        let again = pick_up_kept_runs(&state, &paths).await.expect("not paused");
        assert_eq!(again, WaitingRunPass::default());
        assert_eq!(recorded(&state).await, 2);
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_kept_run_the_database_already_holds_is_not_recorded_twice() {
        let dir = scratch_dir("twice");
        let paths = HookPaths::under(&dir);
        let state = companion(&dir).await;
        let run = a_run("agent-one");
        // The server took the run, but the sender never heard and kept its copy.
        pipeline::analyze_and_store(&state, run.clone()).await.unwrap();
        keep(&paths, &run);

        let pass = pick_up_kept_runs(&state, &paths).await.expect("not paused");
        assert_eq!(pass.delivered, 1, "the copy is cleared as delivered");
        assert_eq!(recorded(&state).await, 1, "and the run is in the database once");
        assert_eq!(waiting(&paths), 0);
        assert!(
            state.problems().snapshot().active.is_empty(),
            "a copy of a run that is already there is not a problem"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_run_a_hook_is_sending_at_this_moment_is_left_to_the_hook() {
        let dir = scratch_dir("claimed");
        let paths = HookPaths::under(&dir);
        let state = companion(&dir).await;
        let being_sent = keep(&paths, &a_run("agent-one"));
        let free = a_run("agent-two");
        keep(&paths, &free);
        // The hook's claim on the first run.
        let claim = PathBuf::from(format!("{}.lock", being_sent.display()));
        fs::write(&claim, "").unwrap();

        let pass = pick_up_kept_runs(&state, &paths).await.expect("not paused");
        assert_eq!(pass.delivered, 1);
        assert_eq!(recorded(&state).await, 1);
        assert!(state.store.get_analyzed_run(free.id, None).await.unwrap().is_some());
        assert!(being_sent.exists(), "the claimed run is still the hook's to send");
        assert!(claim.exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn while_capture_is_paused_the_kept_runs_are_left_alone() {
        let dir = scratch_dir("paused");
        let paths = HookPaths::under(&dir);
        let state = companion(&dir).await;
        let run_file = keep(&paths, &a_run("agent-one"));
        let pause_file = pause::pause_file_in(&dir);
        pause::write_pause(
            &pause_file,
            &pause::PauseState {
                paused_at: Utc::now(),
                until: None,
                reason: None,
            },
        )
        .unwrap();

        assert!(pick_up_kept_runs(&state, &paths).await.is_none());
        assert_eq!(recorded(&state).await, 0);
        assert!(run_file.exists());
        assert!(!paths.status_file.exists(), "the delivery record was not written");
        assert_eq!(pause::not_recorded_count(&pause_file), 0, "a kept run is not lost to the pause");

        // After `failuremode resume` the next look records it.
        fs::remove_file(&pause_file).unwrap();
        let pass = pick_up_kept_runs(&state, &paths).await.expect("not paused");
        assert_eq!(pass.delivered, 1);
        assert_eq!(recorded(&state).await, 1);
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_saved_file_that_is_not_a_run_is_given_up_on_and_counted() {
        let dir = scratch_dir("unreadable");
        let paths = HookPaths::under(&dir);
        let state = companion(&dir).await;
        fs::create_dir_all(&paths.undelivered_dir).unwrap();
        fs::write(
            paths.undelivered_dir.join("20260101T000000Z-odd.json"),
            r#"{"not":"a run"}"#,
        )
        .unwrap();
        let good = a_run("agent-one");
        keep(&paths, &good);

        let pass = pick_up_kept_runs(&state, &paths).await.expect("not paused");
        assert_eq!((pass.delivered, pass.given_up), (1, 1));
        assert_eq!(recorded(&state).await, 1);
        let status = read_hook_status(&paths.status_file).unwrap().unwrap();
        assert_eq!(status.dropped_count, 1);
        assert_eq!(
            status.last_dropped_reason.as_deref(),
            Some("the saved run is not something FailureMode can read")
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_running_companion_picks_up_at_startup_and_again_on_its_timer() {
        let dir = scratch_dir("timer");
        let paths = HookPaths::under(&dir);
        let state = companion(&dir).await;
        keep(&paths, &a_run("before-start"));

        let pickup = spawn_kept_run_pickup(state.clone(), paths.clone(), Duration::from_millis(40));
        let reaches = |wanted: usize| {
            let state = state.clone();
            async move {
                for _ in 0..200 {
                    if recorded(&state).await == wanted {
                        return true;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                false
            }
        };
        assert!(reaches(1).await, "the run waiting at startup was recorded");

        // A run kept while the companion is already running is found by the timer.
        keep(&paths, &a_run("while-running"));
        assert!(reaches(2).await, "the run kept later was recorded by the timer");
        pickup.abort();
        let _ = fs::remove_dir_all(&dir);
    }
}
