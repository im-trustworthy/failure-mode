//! The pause switch: one small file that every part of FailureMode reads.
//!
//! Capture is paused while `paused.json` exists and its `until` is `null` or still in the
//! future. A file whose `until` has passed means capture is on again. The hook, the other
//! capture adapters, the companion and the dashboard all use these helpers, so there is one
//! answer to "is it paused?".
//!
//! Beside the pause file sits a small tally of the runs that arrived while capture was
//! paused and were not recorded. Every process that turns a run away adds to it, so
//! `failuremode status`, `failuremode doctor` and the dashboard all show the same number.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// The contents of `paused.json`. The three keys are always written.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PauseState {
    /// When capture was paused.
    pub paused_at: DateTime<Utc>,
    /// When capture turns itself back on. `null` means "until someone resumes it".
    pub until: Option<DateTime<Utc>>,
    /// Why it was paused, when the person said.
    pub reason: Option<String>,
}

impl PauseState {
    /// True when this pause is still in force at `now`.
    pub fn is_active_at(&self, now: DateTime<Utc>) -> bool {
        self.until.is_none_or(|until| until > now)
    }
}

/// What the pause file says at one moment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PauseReading {
    /// No pause file, or one whose time has passed. Capture is on.
    NotPaused,
    /// Capture is paused.
    Paused(PauseState),
    /// The file is there but cannot be understood. Capture is treated as paused,
    /// because the person who made the file asked for nothing to be recorded.
    Unreadable(String),
}

impl PauseReading {
    pub fn is_paused(&self) -> bool {
        !matches!(self, PauseReading::NotPaused)
    }
}

/// `paused.json` inside a FailureMode data folder.
pub fn pause_file_in(data_dir: &Path) -> PathBuf {
    data_dir.join("paused.json")
}

/// `$HOME/.failuremode/paused.json`.
pub fn default_pause_file() -> PathBuf {
    pause_file_in(&crate::claude_hook::default_data_dir())
}

/// Reads the pause file as written, without judging whether it is still in force.
/// `Ok(None)` means there is no file.
pub fn read_pause_file(path: &Path) -> Result<Option<PauseState>> {
    let raw = match fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => {
            return Err(err).with_context(|| format!("failed to read '{}'", path.display()))
        }
    };
    let state = serde_json::from_str(&raw)
        .with_context(|| format!("invalid pause file '{}'", path.display()))?;
    Ok(Some(state))
}

/// Says whether capture is paused at `now`.
pub fn read_pause(path: &Path, now: DateTime<Utc>) -> PauseReading {
    match read_pause_file(path) {
        Ok(None) => PauseReading::NotPaused,
        Ok(Some(state)) if state.is_active_at(now) => PauseReading::Paused(state),
        Ok(Some(_)) => PauseReading::NotPaused,
        Err(err) => PauseReading::Unreadable(format!("{err:#}")),
    }
}

/// True when nothing should be recorded right now.
pub fn is_paused(path: &Path) -> bool {
    read_pause(path, Utc::now()).is_paused()
}

/// Writes the pause file in one step, so a reader never sees half of it.
pub fn write_pause(path: &Path, state: &PauseState) -> Result<()> {
    if let Some(parent) = path.parent() {
        crate::private_fs::create_private_dir_all(parent)
            .with_context(|| format!("failed to create '{}'", parent.display()))?;
    }
    let mut body = serde_json::to_string_pretty(state)?;
    body.push('\n');
    let mut tmp = path.as_os_str().to_os_string();
    tmp.push(format!(".tmp-{}", std::process::id()));
    let tmp = PathBuf::from(tmp);
    crate::private_fs::write_private(&tmp, body.as_bytes())
        .with_context(|| format!("failed to write '{}'", tmp.display()))?;
    fs::rename(&tmp, path)
        .inspect_err(|_| {
            let _ = fs::remove_file(&tmp);
        })
        .with_context(|| format!("failed to write '{}'", path.display()))
}

/// Deletes the pause file. Returns `false` when there was none.
pub fn clear_pause(path: &Path) -> Result<bool> {
    match fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err).with_context(|| format!("failed to remove '{}'", path.display())),
    }
}

/// The tally of runs not recorded during the current pause. It sits beside the pause file
/// and holds one byte for every run turned away, so its size is the count.
pub fn not_recorded_file_for(pause_file: &Path) -> PathBuf {
    pause_file.with_file_name("paused-not-recorded")
}

/// The most one call may add to the tally, so a single huge batch cannot fill the disk.
const MAX_TALLY_PER_CALL: u64 = 64 * 1024;

/// Adds `count` to the tally of runs that arrived while capture was paused. Appending is
/// safe when the hook, an adapter and the companion all do it at the same moment. A tally
/// that cannot be written is skipped: counting must never break the caller.
pub fn note_not_recorded(pause_file: &Path, count: u64) {
    if count == 0 {
        return;
    }
    let tally = not_recorded_file_for(pause_file);
    if let Some(parent) = tally.parent() {
        let _ = crate::private_fs::create_private_dir_all(parent);
    }
    let marks = vec![b'.'; count.min(MAX_TALLY_PER_CALL) as usize];
    let written = crate::private_fs::open_private_append(&tally)
        .and_then(|mut file| file.write_all(&marks));
    if let Err(err) = written {
        tracing::debug!(error = %err, "Could not count a run that was not recorded (fail-open)");
    }
}

/// How many runs arrived during the current pause and were not recorded.
pub fn not_recorded_count(pause_file: &Path) -> u64 {
    fs::metadata(not_recorded_file_for(pause_file))
        .map(|meta| meta.len())
        .unwrap_or(0)
}

/// Starts the tally again from zero. Called when a new pause begins and when one ends.
pub fn clear_not_recorded(pause_file: &Path) {
    let _ = fs::remove_file(not_recorded_file_for(pause_file));
    let _ = fs::remove_dir_all(session_marks_dir(pause_file));
}

/// Where the hook notes which agent sessions used a tool during the current pause. Each
/// note is an empty file named after the session. Nothing the agent did is written down;
/// the notes exist so the end of such a run can be counted once, and they are deleted with
/// the tally.
fn session_marks_dir(pause_file: &Path) -> PathBuf {
    pause_file.with_file_name("paused-sessions")
}

/// Notes that a session used a tool while capture was paused. `session_key` must already
/// be safe to use as a file name.
pub fn mark_session_active(pause_file: &Path, session_key: &str) {
    let dir = session_marks_dir(pause_file);
    if crate::private_fs::create_private_dir_all(&dir).is_ok() {
        let _ = crate::private_fs::open_private_append(&dir.join(session_key));
    }
}

/// Removes the note for a session. Returns `true` when there was one.
pub fn take_session_mark(pause_file: &Path, session_key: &str) -> bool {
    fs::remove_file(session_marks_dir(pause_file).join(session_key)).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "fm-pause-{name}-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4().simple()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn the_tally_counts_every_run_and_starts_again_from_zero() {
        let dir = scratch("tally");
        let pause_file = pause_file_in(&dir);

        assert_eq!(not_recorded_count(&pause_file), 0);
        note_not_recorded(&pause_file, 1);
        note_not_recorded(&pause_file, 3);
        note_not_recorded(&pause_file, 0);
        assert_eq!(not_recorded_count(&pause_file), 4);

        mark_session_active(&pause_file, "s1");
        assert!(take_session_mark(&pause_file, "s1"));
        assert!(!take_session_mark(&pause_file, "s1"));
        mark_session_active(&pause_file, "s2");

        clear_not_recorded(&pause_file);
        assert_eq!(not_recorded_count(&pause_file), 0);
        assert!(!take_session_mark(&pause_file, "s2"), "marks go with the tally");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_pause_whose_time_has_passed_is_not_a_pause() {
        let dir = scratch("expired");
        let pause_file = pause_file_in(&dir);
        let now = Utc::now();
        write_pause(
            &pause_file,
            &PauseState {
                paused_at: now - chrono::Duration::hours(2),
                until: Some(now - chrono::Duration::hours(1)),
                reason: None,
            },
        )
        .unwrap();
        assert_eq!(read_pause(&pause_file, now), PauseReading::NotPaused);
        let _ = fs::remove_dir_all(&dir);
    }
}
