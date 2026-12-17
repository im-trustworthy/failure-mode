use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result};

/// Configuration for generating and installing native OS daemon definitions (`launchd` / `systemd`).
#[derive(Debug, Clone)]
pub struct DaemonInstallSpec {
    pub binary_path: String,
    pub host: String,
    pub port: u16,
    pub db_path: String,
    pub department: String,
    pub sync_to: Option<String>,
    pub retention_days: u32,
    pub max_db_mb: u64,
    pub log_dir: PathBuf,
}

#[derive(Debug, Clone)]
pub struct DaemonInstallOutcome {
    pub service_path: PathBuf,
    pub service_content: String,
    /// True only when the operating system confirms the service is loaded.
    pub loaded: bool,
    pub platform: &'static str,
    /// Why the service did not load, when loading was asked for and did not happen.
    pub load_error: Option<String>,
}

/// What `uninstall` found and did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DaemonUninstallOutcome {
    pub service_path: PathBuf,
    /// False when there was no service file to remove.
    pub found: bool,
    /// True when the service file is gone.
    pub removed: bool,
    /// Why the running service could not be stopped. The service file is left in place
    /// when this is set, so the service can still be stopped and removed later.
    pub unload_error: Option<String>,
    /// Something small that went wrong after the service file was deleted.
    pub cleanup_warning: Option<String>,
}

/// The launchd label of the background service on macOS.
pub const LAUNCHD_LABEL: &str = "io.failuremode.agent";
/// The systemd unit name of the background service on Linux.
pub const SYSTEMD_UNIT: &str = "failuremode.service";

/// The only door to `launchctl` and `systemctl`. Every command that starts, stops or asks
/// about the background service goes through this trait, so tests hand in a stand-in and
/// the real one is reached only when a person runs the command.
pub trait ServiceController {
    /// Loads the service file and starts the service, now and at every login.
    fn load(&self, service_path: &Path) -> Result<(), String>;
    /// Stops the service and keeps it from starting at login. The service file stays.
    fn unload(&self, service_path: &Path) -> Result<(), String>;
    /// Whether the operating system currently has the service loaded.
    fn is_loaded(&self) -> Result<bool, String>;
    /// Called after the service file has been deleted.
    fn service_file_removed(&self) -> Result<(), String> {
        Ok(())
    }
}

/// Talks to the real `launchctl` (macOS) or `systemctl --user` (Linux).
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemServiceController;

/// Runs one service-manager command and returns what it printed, or why it failed.
fn run_service_command(program: &str, args: &[&str]) -> Result<String, String> {
    let output = Command::new(program)
        .args(args)
        .output()
        .map_err(|err| format!("could not run `{program}`: {err}"))?;
    let said = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let said = said.trim().to_string();
    if output.status.success() {
        Ok(said)
    } else if said.is_empty() {
        Err(format!("`{program} {}` failed ({})", args.join(" "), output.status))
    } else {
        Err(format!("`{program} {}` failed: {said}", args.join(" ")))
    }
}

impl ServiceController for SystemServiceController {
    fn load(&self, service_path: &Path) -> Result<(), String> {
        if cfg!(target_os = "macos") {
            let path = service_path.display().to_string();
            let said = run_service_command("launchctl", &["load", "-w", &path])?;
            // `launchctl load` can print a failure and still exit with success.
            if said.to_ascii_lowercase().contains("failed") {
                return Err(format!("`launchctl load -w {path}` said: {said}"));
            }
            Ok(())
        } else {
            run_service_command("systemctl", &["--user", "daemon-reload"])?;
            run_service_command("systemctl", &["--user", "enable", "--now", SYSTEMD_UNIT])
                .map(|_| ())
        }
    }

    fn unload(&self, service_path: &Path) -> Result<(), String> {
        if cfg!(target_os = "macos") {
            let path = service_path.display().to_string();
            let said = run_service_command("launchctl", &["unload", "-w", &path])?;
            if said.to_ascii_lowercase().contains("failed") {
                return Err(format!("`launchctl unload -w {path}` said: {said}"));
            }
            Ok(())
        } else {
            run_service_command("systemctl", &["--user", "disable", "--now", SYSTEMD_UNIT])
                .map(|_| ())
        }
    }

    fn is_loaded(&self) -> Result<bool, String> {
        let output = if cfg!(target_os = "macos") {
            Command::new("launchctl")
                .args(["list", LAUNCHD_LABEL])
                .output()
                .map_err(|err| format!("could not run `launchctl`: {err}"))?
        } else {
            Command::new("systemctl")
                .args(["--user", "is-active", "--quiet", SYSTEMD_UNIT])
                .output()
                .map_err(|err| format!("could not run `systemctl`: {err}"))?
        };
        Ok(output.status.success())
    }

    fn service_file_removed(&self) -> Result<(), String> {
        if cfg!(target_os = "macos") {
            Ok(())
        } else {
            run_service_command("systemctl", &["--user", "daemon-reload"]).map(|_| ())
        }
    }
}

/// Renders a macOS `launchd` LaunchAgent plist (`io.failuremode.agent`).
pub fn render_launchd_plist(spec: &DaemonInstallSpec) -> String {
    let mut args = vec![
        spec.binary_path.clone(),
        "local".to_string(),
        "--host".to_string(),
        spec.host.clone(),
        "--port".to_string(),
        spec.port.to_string(),
        "--db".to_string(),
        spec.db_path.clone(),
        "--department".to_string(),
        spec.department.clone(),
        "--retention-days".to_string(),
        spec.retention_days.to_string(),
        "--max-db-mb".to_string(),
        spec.max_db_mb.to_string(),
    ];
    if let Some(ref hub) = spec.sync_to {
        args.push("--sync-to".to_string());
        args.push(hub.clone());
    }

    let args_xml = args
        .iter()
        .map(|a| format!("        <string>{}</string>", xml_escape(a)))
        .collect::<Vec<_>>()
        .join("\n");

    let stdout_log = spec.log_dir.join("failuremode.stdout.log");
    let stderr_log = spec.log_dir.join("failuremode.stderr.log");

    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>io.failuremode.agent</string>
    <key>ProgramArguments</key>
    <array>
{args_xml}
    </array>
    <key>RunAtLoad</key>
    <true/>
    <key>KeepAlive</key>
    <true/>
    <key>StandardOutPath</key>
    <string>{stdout}</string>
    <key>StandardErrorPath</key>
    <string>{stderr}</string>
</dict>
</plist>
"#,
        stdout = xml_escape(&stdout_log.display().to_string()),
        stderr = xml_escape(&stderr_log.display().to_string()),
    )
}

/// Renders a Linux `systemd --user` service unit (`failuremode.service`).
pub fn render_systemd_unit(spec: &DaemonInstallSpec) -> String {
    let mut exec = format!(
        "{} local --host {} --port {} --db {} --department {} --retention-days {} --max-db-mb {}",
        spec.binary_path,
        spec.host,
        spec.port,
        spec.db_path,
        spec.department,
        spec.retention_days,
        spec.max_db_mb,
    );
    if let Some(ref hub) = spec.sync_to {
        exec.push_str(&format!(" --sync-to {hub}"));
    }

    format!(
        r#"[Unit]
Description=FailureMode local companion: silent failure detection for AI agents
After=network-online.target

[Service]
Type=simple
ExecStart={exec}
Restart=always
RestartSec=3

[Install]
WantedBy=default.target
"#
    )
}

pub fn default_service_path() -> (PathBuf, &'static str) {
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_string());
    let trimmed = home.trim_end_matches('/');
    service_path_under(Path::new(if trimmed.is_empty() { "/" } else { trimmed }))
}

/// Where the service file lives for a given home folder, and which service manager reads it.
pub fn service_path_under(home: &Path) -> (PathBuf, &'static str) {
    if cfg!(target_os = "macos") {
        (
            home.join("Library/LaunchAgents")
                .join(format!("{LAUNCHD_LABEL}.plist")),
            "macos-launchd",
        )
    } else {
        (
            home.join(".config/systemd/user").join(SYSTEMD_UNIT),
            "linux-systemd",
        )
    }
}

/// Writes the native service unit and optionally registers/starts it via `launchctl` or `systemctl`.
pub fn install_daemon(
    spec: &DaemonInstallSpec,
    service_path_override: Option<&Path>,
    dry_run: bool,
    load_service: bool,
) -> Result<DaemonInstallOutcome> {
    install_daemon_with(
        &SystemServiceController,
        spec,
        service_path_override,
        dry_run,
        load_service,
    )
}

/// [`install_daemon`] with the service controller given by the caller. A service that does
/// not load is reported in `load_error`; the service file is still written.
pub fn install_daemon_with(
    controller: &dyn ServiceController,
    spec: &DaemonInstallSpec,
    service_path_override: Option<&Path>,
    dry_run: bool,
    load_service: bool,
) -> Result<DaemonInstallOutcome> {
    let (default_path, platform) = default_service_path();
    let service_path = service_path_override
        .map(PathBuf::from)
        .unwrap_or(default_path);

    let service_content = if cfg!(target_os = "macos") {
        render_launchd_plist(spec)
    } else {
        render_systemd_unit(spec)
    };

    if dry_run {
        return Ok(DaemonInstallOutcome {
            service_path,
            service_content,
            loaded: false,
            platform,
            load_error: None,
        });
    }

    // A service that is already running keeps its old settings until it is stopped, so stop
    // it before the file changes under it.
    let mut load_error = None;
    if load_service && service_path.exists() && controller.is_loaded().unwrap_or(false) {
        if let Err(err) = controller.unload(&service_path) {
            load_error = Some(format!(
                "the service that was already running could not be stopped first: {err}"
            ));
        }
    }

    fs::create_dir_all(&spec.log_dir)
        .with_context(|| format!("failed to create log dir '{}'", spec.log_dir.display()))?;
    if let Some(parent) = service_path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("failed to create service dir '{}'", parent.display()))?;
    }
    fs::write(&service_path, &service_content)
        .with_context(|| format!("failed to write service file '{}'", service_path.display()))?;

    let mut loaded = false;
    if load_service && load_error.is_none() {
        match controller.load(&service_path) {
            Err(err) => load_error = Some(err),
            Ok(()) => match controller.is_loaded() {
                Ok(true) => loaded = true,
                Ok(false) => {
                    load_error = Some(
                        "the load command finished, but the service is not loaded".to_string(),
                    )
                }
                Err(err) => {
                    load_error = Some(format!(
                        "the load command finished, but the service could not be checked: {err}"
                    ))
                }
            },
        }
    }

    Ok(DaemonInstallOutcome {
        service_path,
        service_content,
        loaded,
        platform,
        load_error,
    })
}

/// Unloads and deletes the native OS service unit. Returns whether a service file was removed.
pub fn uninstall_daemon(service_path_override: Option<&Path>, unload: bool) -> Result<bool> {
    let outcome = uninstall_daemon_with(&SystemServiceController, service_path_override, unload)?;
    if let Some(err) = outcome.unload_error {
        anyhow::bail!("the background service could not be stopped: {err}");
    }
    Ok(outcome.removed)
}

/// [`uninstall_daemon`] with the service controller given by the caller. When the running
/// service cannot be stopped the service file is kept and `unload_error` says why.
pub fn uninstall_daemon_with(
    controller: &dyn ServiceController,
    service_path_override: Option<&Path>,
    unload: bool,
) -> Result<DaemonUninstallOutcome> {
    let (default_path, _) = default_service_path();
    let service_path = service_path_override
        .map(PathBuf::from)
        .unwrap_or(default_path);

    if !service_path.exists() {
        return Ok(DaemonUninstallOutcome {
            service_path,
            found: false,
            removed: false,
            unload_error: None,
            cleanup_warning: None,
        });
    }

    if unload {
        // A service that is not loaded has nothing to stop. When the check itself fails,
        // try to stop it anyway and report what the stop command says.
        let needs_unload = controller.is_loaded().unwrap_or(true);
        if needs_unload {
            if let Err(err) = controller.unload(&service_path) {
                return Ok(DaemonUninstallOutcome {
                    service_path,
                    found: true,
                    removed: false,
                    unload_error: Some(err),
                    cleanup_warning: None,
                });
            }
        }
    }

    fs::remove_file(&service_path)
        .with_context(|| format!("failed to remove '{}'", service_path.display()))?;
    let cleanup_warning = if unload {
        controller.service_file_removed().err()
    } else {
        None
    };
    Ok(DaemonUninstallOutcome {
        service_path,
        found: true,
        removed: true,
        unload_error: None,
        cleanup_warning,
    })
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}
