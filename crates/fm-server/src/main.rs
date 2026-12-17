use std::io::{IsTerminal as _, Read as _};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result};
use clap::Parser;
use fm_capture::claude_hook::{
    connect_claude_settings, connect_mcp_config, default_data_dir, disconnect_claude_settings,
    disconnect_mcp_config, note_hook_event_while_paused, process_claude_hook_event,
    DisconnectResult, HookPaths,
};
use fm_capture::llm_proxy::{run_llm_proxy, ProxyConfig, UpstreamProvider};
use fm_capture::mcp_http::{run_mcp_http_wrapper, McpHttpConfig};
use fm_capture::mcp_wrap::run_mcp_wrapper;
use fm_capture::CaptureConfig;
use fm_detect::{evaluate_replay_fixture, Tier1Detector};
use fm_redact::Redactor;
use fm_server::auth::AuthRateLimiter;
use fm_server::capture_pause::{spawn_pause_watcher, CapturePause};
use fm_server::cli::{
    bootstrap_api_keys, build_critic_worker, expand_tilde_path, Cli, Commands, ConnectArgs,
    ConnectTarget, DisconnectArgs, DisconnectTarget, DoctorArgs, HookArgs, InstallArgs,
    LocalArgs, McpArgs, OpenArgs, PauseArgs, ProxyArgs, RemoveArgs, ReplayArgs, ResumeArgs, ServerArgs,
    ServiceControlArgs, StatusArgs, UninstallArgs, UpdateArgs, WrapArgs, WrapHttpArgs,
};
use fm_server::config::FileConfig;
use fm_server::daemon::{
    install_daemon_with, uninstall_daemon_with, DaemonInstallSpec, SystemServiceController,
};
use fm_server::lifecycle::{
    self, confirm_removal, gather_status, pause_capture, remove_everything, render_remove,
    install_service, render_status, resume_capture, start_service, stop_service, InstallShown,
    Locations, RemoveOptions, ServiceActionReport, StatusInputs, WaitPolicy,
};
use fm_server::doctor::{run_doctor, TimeStyle};
use fm_server::ingest_queue::IngestQueue;
use fm_server::kept_runs::{spawn_kept_run_pickup, PICKUP_INTERVAL};
use fm_server::mcp_server::run_mcp_stdio;
use fm_server::mcp_setup::SetupContext;
use fm_server::open::{
    no_browser_reason_here, open_dashboard, show_in_browser, DashboardOpener, HubSources,
    OpenRequest, SystemBrowser, Target,
};
use fm_server::state::{default_host_id, AppState, ServerMode, SyncConfig, WebhookConfig};
use fm_server::sync::spawn_sync_loop;
use fm_server::updater::check_for_update;
use fm_server::build_router;
use fm_store::{connect_store, Store};
use tokio::net::TcpListener;
use tracing_subscriber::EnvFilter;

/// What is logged when `RUST_LOG` is not set. `failuremode` is this program's own module: it
/// logs the line that says where the server listens. The sentences for a person (where to
/// open the dashboard, and the admin key a new hub makes for itself) are printed, not
/// logged, so they appear whatever `RUST_LOG` says.
const DEFAULT_LOG_FILTER: &str =
    "failuremode=info,fm_server=info,fm_capture=info,fm_critic=info,tower_http=info";

#[tokio::main]
async fn main() -> Result<()> {
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new(DEFAULT_LOG_FILTER));
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        // Colour codes are for a terminal. In a log file they are noise around every word.
        .with_ansi(std::io::stderr().is_terminal())
        .with_env_filter(filter)
        .with_target(false)
        .init();

    let cli = Cli::parse();

    match cli.command {
        Commands::Local(args) => run_local(args).await,
        Commands::Open(args) => run_open(args).await,
        Commands::Server(args) => run_server(args).await,
        Commands::Wrap(args) => run_wrap(args).await,
        Commands::WrapHttp(args) => run_wrap_http(args).await,
        Commands::Hook(args) => run_hook(args).await,
        Commands::Connect(args) => run_connect(args),
        Commands::Proxy(args) => run_proxy(args).await,
        Commands::Install(args) => run_install(args).await,
        Commands::Uninstall(args) => run_uninstall(args),
        Commands::Status(args) => run_status(args).await,
        Commands::Pause(args) => run_pause(args),
        Commands::Resume(args) => run_resume(args),
        Commands::Stop(args) => run_stop(args).await,
        Commands::Start(args) => run_start(args).await,
        Commands::Disconnect(args) => run_disconnect(args),
        Commands::Remove(args) => run_remove(args).await,
        Commands::Doctor(args) => run_doctor_cmd(args).await,
        Commands::Replay(args) => run_replay(args),
        Commands::Mcp(args) => run_mcp(args).await,
        Commands::Update(args) => run_update(args).await,
        Commands::StripBinary(args) => run_strip_binary(args).await,
    }
}

async fn run_strip_binary(args: fm_server::cli::StripBinaryArgs) -> Result<()> {
    let db_path = expand_tilde_path(&args.db);
    if !db_path.contains("://") && !std::path::Path::new(&db_path).exists() {
        anyhow::bail!("There is no database at '{db_path}'. Pass --db with the path of the one to go through.");
    }
    let store = connect_store(&db_path)
        .await
        .with_context(|| format!("failed to open store at '{db_path}'"))?;
    let report = fm_server::strip_stored::strip_stored_binary(store.as_ref(), args.apply).await?;
    if args.json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        for line in report.lines() {
            println!("{line}");
        }
    }
    Ok(())
}

async fn run_update(args: UpdateArgs) -> Result<()> {
    let check = check_for_update(args.releases_url.as_deref()).await;
    for line in check.lines() {
        println!("{line}");
    }
    // "Up to date" is only ever printed after a release was read and compared. When the
    // check could not be done, the command says why in one sentence and fails.
    if !check.was_checked() {
        std::process::exit(1);
    }
    Ok(())
}

async fn run_mcp(args: McpArgs) -> Result<()> {
    let db_path = expand_tilde_path(&args.db);
    let store = connect_store(&db_path)
        .await
        .with_context(|| format!("failed to open store at '{db_path}'"))?;
    let opener =
        DashboardOpener::for_this_session(Locations::from_env()?, &args.server, args.open_with);
    let setup = SetupContext::new(
        args.server,
        args.api_key,
        Locations::from_env()?,
        current_binary_path(),
    )
    .with_project_dir(std::env::current_dir().ok())
    .with_plugin_start(args.from_plugin);
    run_mcp_stdio(store, setup, opener).await
}

fn run_replay(args: ReplayArgs) -> Result<()> {
    let detector = Tier1Detector::default();
    let mut results = Vec::with_capacity(args.fixtures.len());
    let mut all_passed = true;

    for path in &args.fixtures {
        let raw = std::fs::read_to_string(path)
            .with_context(|| format!("failed to read replay fixture '{}'", path.display()))?;
        let fixture: fm_core::ReplayFixture = serde_json::from_str(&raw)
            .with_context(|| format!("invalid ReplayFixture JSON in '{}'", path.display()))?;
        let res = evaluate_replay_fixture(&detector, &fixture, args.expect_healthy);
        if !res.passed {
            all_passed = false;
        }
        results.push(res);
    }

    if args.json {
        println!("{}", serde_json::to_string_pretty(&results)?);
    } else {
        for r in &results {
            let badge = if r.passed { "[PASS]" } else { "[FAIL]" };
            // The words the reports and the dashboard use. `--json` keeps the code's names.
            println!(
                "{badge} {} — {}",
                r.fixture_name,
                r.plain_message(args.expect_healthy)
            );
        }
    }

    if !all_passed {
        std::process::exit(1);
    }
    Ok(())
}

fn current_binary_path() -> String {
    std::env::current_exe()
        .ok()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "failuremode".to_string())
}

async fn run_install(args: InstallArgs) -> Result<()> {
    let binary_path = current_binary_path();
    let log_dir = PathBuf::from(expand_tilde_path("~/.failuremode/logs"));
    let spec = DaemonInstallSpec {
        binary_path,
        host: args.host,
        port: args.port,
        db_path: expand_tilde_path(&args.db),
        department: args.department,
        sync_to: args.sync_to,
        retention_days: args.retention_days,
        max_db_mb: args.max_db_mb,
        log_dir,
    };

    if args.dry_run {
        let outcome = install_daemon_with(&SystemServiceController, &spec, None, true, false)?;
        println!(
            "# Dry run ({}) -> {}\n{}",
            outcome.platform,
            outcome.service_path.display(),
            outcome.service_content
        );
        return Ok(());
    }

    let shown = match Locations::from_env() {
        Ok(locations) => InstallShown {
            database: locations.show(Path::new(&spec.db_path)),
            log_folder: locations.show(&spec.log_dir),
        },
        Err(_) => InstallShown {
            database: spec.db_path.clone(),
            log_folder: spec.log_dir.display().to_string(),
        },
    };
    // About ten seconds for the service to open its database and its port.
    let wait = WaitPolicy {
        attempts: 40,
        delay: std::time::Duration::from_millis(250),
    };
    let report = install_service(
        &SystemServiceController,
        &spec,
        None,
        !args.no_load,
        wait,
        &shown,
    )
    .await?;

    println!(
        "Installed FailureMode service ({}) at {} (loaded={})",
        report.outcome.platform,
        report.outcome.service_path.display(),
        report.outcome.loaded
    );
    println!("{}", report.message);
    if !report.ok {
        std::process::exit(1);
    }
    Ok(())
}

fn run_uninstall(args: UninstallArgs) -> Result<()> {
    let outcome = uninstall_daemon_with(&SystemServiceController, None, !args.no_unload)?;
    if let Some(err) = outcome.unload_error {
        println!("The FailureMode background service could not be stopped, so it was not removed.");
        println!("{err}");
        println!(
            "The service file is still at {}. Try again in a moment.",
            outcome.service_path.display()
        );
        std::process::exit(1);
    }
    if outcome.removed {
        println!("Removed FailureMode background service.");
        if let Some(warning) = outcome.cleanup_warning {
            println!("One small step afterwards did not work: {warning}");
        }
        println!(
            "Your hooks, settings and data are untouched. To take everything out: failuremode remove"
        );
    } else {
        println!("No installed FailureMode background service found.");
    }
    Ok(())
}

/// Claude Code's own settings file: `settings.json` in `CLAUDE_CONFIG_DIR` when that is set,
/// otherwise `~/.claude/settings.json`.
fn default_claude_settings() -> PathBuf {
    Locations::from_env()
        .map(|locations| locations.claude_settings)
        .unwrap_or_else(|_| PathBuf::from(expand_tilde_path("~/.claude/settings.json")))
}

/// The folders for this home, with the Claude settings file moved when the person says so.
fn locations_for(settings_path: Option<PathBuf>) -> Result<Locations> {
    let mut locations = Locations::from_env()?;
    if let Some(path) = settings_path {
        locations.claude_settings = path;
    }
    Ok(locations)
}

async fn run_status(args: StatusArgs) -> Result<()> {
    let locations = locations_for(args.settings_path)?;
    let binary_path = current_binary_path();
    let now = chrono::Utc::now();
    let report = gather_status(StatusInputs {
        locations: &locations,
        controller: &SystemServiceController,
        server_url: &args.server,
        binary_path: &binary_path,
        hub_url_from_env: std::env::var("FM_HUB_URL").ok(),
        now,
    })
    .await;

    if args.json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        print!("{}", render_status(&report, &locations, now));
    }
    Ok(())
}

async fn run_open(args: OpenArgs) -> Result<()> {
    let target = match Target::parse(args.what.as_deref()) {
        Ok(target) => target,
        Err(why) => {
            eprintln!("{why}");
            std::process::exit(2);
        }
    };
    let locations = Locations::from_env()?;
    // `--server` and `--hub` are refused together by the argument parser. `FAILUREMODE_URL`
    // only stands in for `--server`, and is ignored with `--hub`.
    let server = if args.hub {
        None
    } else {
        args.server.or_else(|| std::env::var("FAILUREMODE_URL").ok())
    };
    let outcome = open_dashboard(
        OpenRequest {
            locations: &locations,
            target,
            hub: args.hub,
            print_only: args.print,
            server: server.as_deref(),
            hub_sources: HubSources {
                sync_to_env: std::env::var("FAILUREMODE_SYNC_TO").ok(),
                hub_url_env: std::env::var("FM_HUB_URL").ok(),
            },
            no_browser: no_browser_reason_here(),
        },
        &SystemBrowser {
            program: args.open_with,
        },
    )
    .await;
    for line in &outcome.stdout {
        println!("{line}");
    }
    for line in &outcome.stderr {
        eprintln!("{line}");
    }
    if !outcome.ok {
        std::process::exit(1);
    }
    Ok(())
}

fn run_pause(args: PauseArgs) -> Result<()> {
    let locations = Locations::from_env()?;
    let outcome = pause_capture(
        &locations.pause_file(),
        args.length,
        args.reason,
        chrono::Utc::now(),
    )?;
    if args.json {
        println!("{}", serde_json::to_string_pretty(&outcome)?);
    } else {
        println!("{}", outcome.message);
    }
    Ok(())
}

fn run_resume(args: ResumeArgs) -> Result<()> {
    let locations = Locations::from_env()?;
    let outcome = resume_capture(&locations.pause_file(), chrono::Utc::now())?;
    if args.json {
        println!("{}", serde_json::to_string_pretty(&outcome)?);
    } else {
        println!("{}", outcome.message);
    }
    Ok(())
}

fn finish_service_action(report: ServiceActionReport, json: bool) -> Result<()> {
    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        println!("{}", report.message);
    }
    if !report.ok {
        std::process::exit(1);
    }
    Ok(())
}

async fn run_stop(args: ServiceControlArgs) -> Result<()> {
    let locations = Locations::from_env()?;
    let report = stop_service(
        &locations,
        &SystemServiceController,
        &args.server,
        WaitPolicy::default(),
    )
    .await;
    finish_service_action(report, args.json)
}

async fn run_start(args: ServiceControlArgs) -> Result<()> {
    let locations = Locations::from_env()?;
    let report = start_service(
        &locations,
        &SystemServiceController,
        &args.server,
        WaitPolicy::default(),
    )
    .await;
    finish_service_action(report, args.json)
}

fn print_disconnect(result: &DisconnectResult, json: bool) -> Result<()> {
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "config_path": result.config_path,
                "changed": result.changed,
                "removed": result.removed,
                "backup_path": result.backup_path,
                "restored_from": result.restored_from,
                "summary": result.summary,
            }))?
        );
        return Ok(());
    }
    println!("{}", result.summary);
    if let Some(backup) = &result.backup_path {
        println!("Backup saved at: {}", backup.display());
    }
    Ok(())
}

fn run_disconnect(args: DisconnectArgs) -> Result<()> {
    let binary_path = current_binary_path();
    match args.target {
        DisconnectTarget::Claude {
            settings_path,
            json,
        } => {
            let path = settings_path
                .unwrap_or_else(default_claude_settings);
            let result = disconnect_claude_settings(&path, &binary_path)?;
            print_disconnect(&result, json)?;
            if result.changed && !json {
                println!("Claude Code sessions that are already open keep the old hooks until you restart them.");
            }
        }
        DisconnectTarget::Mcp {
            config,
            server_name,
            json,
        } => {
            let result = disconnect_mcp_config(&config, server_name.as_deref(), &binary_path)?;
            print_disconnect(&result, json)?;
            if result.changed && !json {
                println!("Restart the app that reads this file so it starts the server the old way.");
            }
        }
    }
    Ok(())
}

async fn run_remove(args: RemoveArgs) -> Result<()> {
    let locations = locations_for(args.settings_path)?;
    let mut delete_data = args.delete_data;

    if !args.dry_run && !args.yes {
        if args.json || !std::io::stdin().is_terminal() {
            anyhow::bail!(
                "`failuremode remove` asks before it removes anything, and there is no terminal to ask in. \
                 Add --yes to go ahead, or --dry-run to see what it would do."
            );
        }
        let consent = confirm_removal(
            &mut std::io::stdin().lock(),
            &mut std::io::stdout(),
            &locations,
            args.delete_data,
        )?;
        if !consent.proceed {
            println!("Nothing was changed.");
            return Ok(());
        }
        delete_data = consent.delete_data;
        println!();
    }

    let report = remove_everything(
        &locations,
        &SystemServiceController,
        &RemoveOptions {
            dry_run: args.dry_run,
            delete_data,
            binary_path: current_binary_path(),
            server_url: args.server,
        },
    )
    .await;

    if args.json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        print!("{}", render_remove(&report));
    }
    if !report.ok {
        std::process::exit(1);
    }
    Ok(())
}

async fn run_doctor_cmd(args: DoctorArgs) -> Result<()> {
    let db_path = expand_tilde_path(&args.db);
    let claude_settings = args.settings_path.unwrap_or_else(default_claude_settings);
    // A person reads times on their own clock, as `failuremode status` shows them. The
    // JSON keeps the times it always had, in UTC.
    let times = if args.json {
        TimeStyle::Utc
    } else {
        TimeStyle::Local
    };
    let report = run_doctor(
        &args.server,
        &db_path,
        &claude_settings,
        args.config.as_deref(),
        args.max_db_mb,
        times,
        args.sync_to.as_deref(),
        args.sync_api_key.as_deref(),
    )
    .await;

    if args.json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        println!("FailureMode Doctor (v{})", report.version);
        // Said before anything else: with FailureMode not running, little else matters.
        if let Some(not_running) = &report.not_running {
            for line in not_running.lines() {
                println!("{line}");
            }
        }
        println!("------------------------------------------------------------------------");
        for chk in &report.checks {
            println!("{} {:<24} {}", chk.status.badge(), chk.name, chk.detail);
        }
        println!("------------------------------------------------------------------------");
        println!("{}", report.overall_line());
    }

    // The exit code is unchanged: it fails only when a check failed. A warning shows in the
    // overall line and in the `overall` field of the JSON.
    if report.has_failures() {
        std::process::exit(1);
    }
    Ok(())
}

async fn run_wrap(args: WrapArgs) -> Result<()> {
    let default_agent = args
        .command
        .first()
        .and_then(|c| PathBuf::from(c).file_name().map(|s| s.to_string_lossy().to_string()))
        .unwrap_or_else(|| "mcp-server".to_string());
    let mut cfg = CaptureConfig::local_default(args.agent_id.unwrap_or(default_agent));
    cfg.server_url = args.server;
    cfg.api_key = args.api_key;
    cfg.department_id = args.department;
    // Honour `failuremode pause`, and keep and count a run FailureMode did not take.
    cfg.data_dir = Some(default_data_dir());

    let code = run_mcp_wrapper(&args.command, cfg, args.pagination_nudge).await?;
    if code != 0 {
        std::process::exit(code);
    }
    Ok(())
}

async fn run_wrap_http(args: WrapHttpArgs) -> Result<()> {
    let mut capture = CaptureConfig::local_default(args.agent_id);
    capture.server_url = args.server;
    capture.api_key = args.api_key;
    capture.department_id = args.department;
    capture.data_dir = Some(default_data_dir());

    let cfg = McpHttpConfig {
        upstream_url: args.upstream,
        capture,
        pagination_nudge: args.pagination_nudge,
    };
    let _ = run_mcp_http_wrapper(&args.host, args.port, cfg).await?;
    Ok(())
}

async fn run_hook(args: HookArgs) -> Result<()> {
    let mut input = String::new();
    let _ = std::io::stdin().read_to_string(&mut input);

    // Paused means nothing is buffered and nothing is sent. The event is read and let go;
    // the end of a run is counted, so the pause shows how much it did not record.
    let pause_file = lifecycle::pause::default_pause_file();
    if lifecycle::pause::is_paused(&pause_file) {
        note_hook_event_while_paused(
            &input,
            args.event.as_deref(),
            &HookPaths::for_home(),
            &pause_file,
        );
        return Ok(());
    }

    let mut cfg = CaptureConfig::local_default(args.agent_id);
    cfg.server_url = args.server;
    cfg.api_key = args.api_key;
    cfg.department_id = args.department;
    cfg.timeout_ms = 500;

    // Strict fail-open: never block or fail Claude Code hooks even if daemon is stopped.
    let _ = process_claude_hook_event(&input, args.event.as_deref(), cfg, None).await;
    Ok(())
}

fn run_connect(args: ConnectArgs) -> Result<()> {
    let binary_path = current_binary_path();

    // What the person has to do before the change takes effect. `disconnect` says the same.
    let (result, next_step) = match args.target {
        ConnectTarget::Claude {
            settings_path,
            server,
        } => {
            let path = settings_path.unwrap_or_else(default_claude_settings);
            (
                connect_claude_settings(&path, &binary_path, &server)?,
                "Restart Claude Code so it picks up the hooks. Sessions that are already open are not recorded.\n\
                 To see that it is connected: failuremode status",
            )
        }
        ConnectTarget::Mcp {
            config,
            server_name,
            server,
        } => (
            connect_mcp_config(&config, &server_name, &binary_path, &server)?,
            "Restart the app that reads this file so it starts the server through FailureMode.",
        ),
    };

    println!("{}", result.summary);
    if let Some(bak) = result.backup_path {
        println!("Backup saved at: {}", bak.display());
    }
    if result.changed {
        println!("{next_step}");
    }
    Ok(())
}

async fn run_proxy(args: ProxyArgs) -> Result<()> {
    let mut capture = CaptureConfig::local_default(args.agent_id);
    capture.server_url = args.server;
    capture.api_key = args.api_key;
    capture.department_id = args.department;
    capture.data_dir = Some(default_data_dir());

    let proxy_cfg = ProxyConfig {
        provider: UpstreamProvider::parse(&args.provider).map_err(anyhow::Error::msg)?,
        upstream_url: args.upstream,
        capture,
        self_heal_retries: args.self_heal_retries,
    };

    let _ = run_llm_proxy(&args.host, args.port, proxy_cfg).await?;
    Ok(())
}

async fn run_local(args: LocalArgs) -> Result<()> {
    let file_cfg = FileConfig::load_with_env_overrides(args.config.as_deref())?;
    let raw_db = file_cfg.db_path.unwrap_or(args.db);
    let db_path = expand_tilde_path(&raw_db);
    let store = connect_store(&db_path)
        .await
        .with_context(|| format!("failed to open local store at '{db_path}'"))?;

    let critic = Arc::new(build_critic_worker(&args.critic)?);

    // The address is taken before anything is created or started, so that a second copy on
    // a port already in use stops here: it makes no key that would never be shown, and it
    // takes no kept run away from the companion that is running.
    let bind_addr = format!("{}:{}", args.host, args.port);
    let listener = TcpListener::bind(&bind_addr)
        .await
        .map_err(|err| could_not_listen(&bind_addr, args.port, err))?;
    let local_addr = listener.local_addr()?;

    let bootstrap = bootstrap_api_keys(
        store.as_ref(),
        args.require_auth,
        args.admin_key.as_deref(),
        None,
        None,
        None,
    )
    .await?;
    let admin_key_given = args.admin_key.as_deref().is_some_and(|key| !key.trim().is_empty());

    let effective_sync_to = args.sync_to.or(file_cfg.hub_url);
    let effective_sync_key = args.sync_api_key.or(file_cfg.enroll_token);
    let sync_config = effective_sync_to
        .as_deref()
        .map(str::trim)
        .filter(|u| !u.is_empty())
        .map(|url| {
            SyncConfig::new(
                url.to_string(),
                effective_sync_key.clone(),
                args.sync_interval_secs,
            )
        });

    let webhook_config = WebhookConfig::new(
        args.alerts_and_web.webhook_url,
        args.alerts_and_web.slack_webhook_url,
        args.alerts_and_web.dashboard_url,
    )
    .with_audience_slack(
        args.alerts_and_web.slack_operator_webhook_url,
        args.alerts_and_web.slack_engineering_webhook_url,
    )
    // With no dashboard address set, an alert links to this companion: the person who gets
    // it is at this computer.
    .with_link_base_when_unset(address_to_open(local_addr));

    let queue_cap = file_cfg
        .ingest_queue_capacity
        .unwrap_or(args.ingest_queue_capacity);
    let ingest_queue = IngestQueue::new(queue_cap);
    let otlp_async = args.otlp_async || file_cfg.otlp_async.unwrap_or(false);
    let retention_days = file_cfg.retention_days.unwrap_or(args.retention_days);
    let max_db_mb = file_cfg.max_db_mb.unwrap_or(args.max_db_mb);

    let state = AppState {
        mode: ServerMode::Local,
        default_department: file_cfg.department_id.unwrap_or(args.department),
        default_user: file_cfg.user_id.unwrap_or(args.user),
        host_id: default_host_id(),
        require_auth: args.require_auth,
        store: store.clone(),
        redactor: Redactor::with_stage(ServerMode::Local.redaction_stage()),
        detector: Tier1Detector::default(),
        critic,
        sync_config,
        webhook_config,
        web_dir: args.alerts_and_web.web_dir,
        ingest_queue: ingest_queue.clone(),
        otlp_async,
        auth_limiter: AuthRateLimiter::default(),
        slack_signing_secret: args.alerts_and_web.slack_signing_secret,
        allowed_hosts: args.alerts_and_web.allowed_hosts,
        // The same file `failuremode pause` writes, so the command line and the dashboard
        // are one switch.
        capture_pause: CapturePause::at(lifecycle::pause::default_pause_file()),
        second_look: Default::default(),
    };
    state.load_admin_scrub_rules().await;

    let ingest_handle = ingest_queue.spawn_worker(state.clone());
    let pause_watch_handle = spawn_pause_watcher(state.clone());
    let sync_handle = spawn_sync_loop(state.clone());
    let retention_handle = spawn_retention_loop(store, retention_days, max_db_mb);
    // Runs that were kept because nothing answered are recorded now, and looked for again
    // once a minute, instead of waiting for the next agent session to bring them along.
    let pickup_handle = spawn_kept_run_pickup(state.clone(), HookPaths::for_home(), PICKUP_INTERVAL);

    log_startup_banner(local_addr, &state, &db_path);
    greet(&Greeting {
        hub: false,
        listening_on: local_addr,
        dashboard_url: state.webhook_config.dashboard_url.as_deref(),
        key: KeyAdvice::from_bootstrap(
            false,
            args.require_auth,
            bootstrap.generated_admin_key.as_deref(),
            admin_key_given,
        ),
    });

    let router = build_router(state);
    if args.open {
        open_once_listening(address_to_open(local_addr), args.open_with);
    }
    axum::serve(
        listener,
        router.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
        .with_graceful_shutdown(shutdown_signal())
        .await
        .context("local server terminated with error")?;

    ingest_handle.abort();
    retention_handle.abort();
    pickup_handle.abort();
    if let Some(handle) = pause_watch_handle {
        handle.abort();
    }
    if let Some(handle) = sync_handle {
        handle.abort();
    }

    Ok(())
}

async fn run_server(args: ServerArgs) -> Result<()> {
    let db_path = expand_tilde_path(&args.db);
    let store = connect_store(&db_path)
        .await
        .with_context(|| format!("failed to open hub store at '{db_path}'"))?;

    let critic = Arc::new(build_critic_worker(&args.critic)?);
    let require_auth = !args.no_auth;

    // The address is taken first. A hub that cannot listen makes no admin key: the key is
    // shown once, at creation, and a hub that stops here would never show it.
    let bind_addr = format!("{}:{}", args.host, args.port);
    let listener = TcpListener::bind(&bind_addr)
        .await
        .map_err(|err| could_not_listen(&bind_addr, args.port, err))?;
    let local_addr = listener.local_addr()?;
    let admin_key_given = args.admin_key.as_deref().is_some_and(|key| !key.trim().is_empty());

    let bootstrap = bootstrap_api_keys(
        store.as_ref(),
        require_auth,
        args.admin_key.as_deref(),
        args.ingest_key.as_deref(),
        args.sync_key.as_deref(),
        args.bootstrap_department.as_deref(),
    )
    .await?;

    let webhook_config = WebhookConfig::new(
        args.alerts_and_web.webhook_url,
        args.alerts_and_web.slack_webhook_url,
        args.alerts_and_web.dashboard_url,
    )
    .with_audience_slack(
        args.alerts_and_web.slack_operator_webhook_url,
        args.alerts_and_web.slack_engineering_webhook_url,
    );

    let ingest_queue = IngestQueue::new(args.ingest_queue_capacity);

    let state = AppState {
        mode: ServerMode::Server,
        default_department: args
            .bootstrap_department
            .unwrap_or_else(|| "default".to_string()),
        default_user: "hub-system".to_string(),
        host_id: default_host_id(),
        require_auth,
        store: store.clone(),
        redactor: Redactor::with_stage(ServerMode::Server.redaction_stage()),
        detector: Tier1Detector::default(),
        critic,
        sync_config: None,
        webhook_config,
        web_dir: args.alerts_and_web.web_dir,
        ingest_queue: ingest_queue.clone(),
        otlp_async: args.otlp_async,
        auth_limiter: AuthRateLimiter::default(),
        slack_signing_secret: args.alerts_and_web.slack_signing_secret,
        allowed_hosts: args.alerts_and_web.allowed_hosts,
        // A hub has no pause switch and ignores the pause file.
        capture_pause: CapturePause::unavailable(),
        second_look: Default::default(),
    };
    state.load_admin_scrub_rules().await;

    let ingest_handle = ingest_queue.spawn_worker(state.clone());
    let retention_handle = spawn_retention_loop(store, args.retention_days, args.max_db_mb);

    log_startup_banner(local_addr, &state, &db_path);
    greet(&Greeting {
        hub: true,
        listening_on: local_addr,
        dashboard_url: state.webhook_config.dashboard_url.as_deref(),
        key: KeyAdvice::from_bootstrap(
            true,
            require_auth,
            bootstrap.generated_admin_key.as_deref(),
            admin_key_given,
        ),
    });

    let router = build_router(state);
    axum::serve(
        listener,
        router.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
        .with_graceful_shutdown(shutdown_signal())
        .await
        .context("hub server terminated with error")?;

    ingest_handle.abort();
    retention_handle.abort();

    Ok(())
}

/// `failuremode local --open`: shows the dashboard in a browser a moment after the server
/// starts taking requests. Where no browser can be opened it says so and gives the address.
/// It never stops the server.
fn open_once_listening(address: String, open_with: Option<String>) {
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        let lines = tokio::task::spawn_blocking(move || {
            let browser = SystemBrowser { program: open_with };
            let (_, lines) = show_in_browser(
                &format!("{address}/"),
                "the FailureMode dashboard",
                &browser,
                no_browser_reason_here(),
            );
            lines
        })
        .await
        .unwrap_or_default();
        for line in lines {
            println!("{line}");
        }
    });
}

/// Why the server could not start listening, with the next step when the port is taken.
fn could_not_listen(bind_addr: &str, port: u16, err: std::io::Error) -> anyhow::Error {
    if err.kind() == std::io::ErrorKind::AddrInUse {
        anyhow::anyhow!(
            "Something is already listening on {bind_addr}, so FailureMode could not start there.\n\
             If that is FailureMode, it is already running: check with `failuremode status --server http://127.0.0.1:{port}`.\n\
             Otherwise choose another port with `--port`."
        )
    } else {
        anyhow::Error::new(err).context(format!("FailureMode could not listen on '{bind_addr}'"))
    }
}

fn spawn_retention_loop(
    store: Arc<dyn Store>,
    retention_days: u32,
    max_db_mb: u64,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let max_age = (retention_days > 0).then_some(retention_days);
        let max_bytes = (max_db_mb > 0).then_some(max_db_mb.saturating_mul(1024 * 1024));
        if max_age.is_none() && max_bytes.is_none() {
            return;
        }
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(3600));
        loop {
            interval.tick().await;
            match store.prune_retention(max_age, max_bytes).await {
                Ok(report)
                    if report.runs_pruned_by_age > 0
                        || report.runs_pruned_by_size > 0
                        || report.synced_outbox_pruned > 0 =>
                {
                    tracing::info!(
                        runs_pruned_by_age = report.runs_pruned_by_age,
                        runs_pruned_by_size = report.runs_pruned_by_size,
                        synced_outbox_pruned = report.synced_outbox_pruned,
                        db_size_bytes = report.db_size_bytes_after,
                        "SQLite retention sweeper reclaimed storage"
                    );
                }
                Ok(_) => {}
                Err(err) => {
                    tracing::warn!(error = %err, "SQLite retention sweep failed");
                }
            }
        }
    })
}

fn log_startup_banner(addr: SocketAddr, state: &AppState, db_path: &str) {
    tracing::info!(
        mode = state.mode.as_str(),
        listen = %format!("http://{addr}"),
        db = db_path,
        auth_required = state.require_auth,
        critic = state.critic.primary().name(),
        sync_target = state
            .sync_config
            .as_ref()
            .map(|c| c.hub_url.as_str())
            .unwrap_or("disabled"),
        "FailureMode server started"
    );
}

/// The address a person at this computer opens. A server that listens on every address
/// (`0.0.0.0`) is reached here at `127.0.0.1`.
fn address_to_open(addr: SocketAddr) -> String {
    let ip = match addr.ip() {
        std::net::IpAddr::V4(ip) if ip.is_unspecified() => std::net::Ipv4Addr::LOCALHOST.into(),
        std::net::IpAddr::V6(ip) if ip.is_unspecified() => std::net::Ipv6Addr::LOCALHOST.into(),
        ip => ip,
    };
    format!("http://{}", SocketAddr::new(ip, addr.port()))
}

/// What a person who has just started the server needs to know about API keys.
#[derive(Debug, Clone, PartialEq, Eq)]
enum KeyAdvice {
    /// The server takes requests without a key and none was asked for: nothing to say.
    NoKeyNeeded,
    /// A hub started with `--no-auth`.
    HubWithoutKeys,
    /// The server made its first admin key a moment ago. This is the only time it is shown.
    Made(String),
    /// The person gave the admin key when starting the server.
    Given,
    /// Keys were made on an earlier start.
    MadeEarlier,
}

impl KeyAdvice {
    fn from_bootstrap(
        hub: bool,
        require_auth: bool,
        generated_admin_key: Option<&str>,
        admin_key_given: bool,
    ) -> Self {
        match (generated_admin_key, require_auth, admin_key_given) {
            (Some(key), _, _) => Self::Made(key.to_string()),
            (None, false, _) if hub => Self::HubWithoutKeys,
            (None, false, _) => Self::NoKeyNeeded,
            (None, true, true) => Self::Given,
            (None, true, false) => Self::MadeEarlier,
        }
    }
}

/// What is said to the person who started `failuremode local` or `failuremode server`.
struct Greeting<'a> {
    hub: bool,
    listening_on: SocketAddr,
    /// The dashboard address given with `--dashboard-url`, when there is one.
    dashboard_url: Option<&'a str>,
    key: KeyAdvice,
}

/// The lines of the greeting. Plain sentences, each one something the person can act on.
fn greeting_lines(greeting: &Greeting<'_>) -> Vec<String> {
    let name = if greeting.hub {
        "The FailureMode hub"
    } else {
        "FailureMode"
    };
    let open = greeting
        .dashboard_url
        .map(|url| url.trim_end_matches('/').to_string())
        .unwrap_or_else(|| address_to_open(greeting.listening_on));
    let mut lines = vec![format!("{name} is running. Open {open}")];
    if greeting.dashboard_url.is_none() && greeting.listening_on.ip().is_unspecified() {
        lines.push(format!(
            "From another computer, use this computer's address and port {}.",
            greeting.listening_on.port()
        ));
    }

    let team_keys = "Create keys for your team in the dashboard under Access.";
    match &greeting.key {
        KeyAdvice::NoKeyNeeded => {}
        KeyAdvice::HubWithoutKeys => lines.push(
            "It was started with --no-auth, so it takes requests without an API key.".to_string(),
        ),
        KeyAdvice::Made(key) => {
            lines.push(String::new());
            lines.push(
                "This is your admin key. Copy it now: it is shown only this once, and it cannot be shown again."
                    .to_string(),
            );
            lines.push(String::new());
            lines.push(format!("    {key}"));
            lines.push(String::new());
            lines.push(format!("Paste it into the dashboard to sign in. {team_keys}"));
        }
        KeyAdvice::Given => lines.push(format!(
            "Sign in with the admin key you started it with. {team_keys}"
        )),
        KeyAdvice::MadeEarlier => lines.push(
            "Sign in with an API key. The first admin key was shown once, when this server first started. If it is lost, stop the server and start it once with FAILUREMODE_ADMIN_KEY set to a new key of 20 characters or more."
                .to_string(),
        ),
    }
    lines
}

/// Prints the greeting. It is printed, not logged, so it is there whatever `RUST_LOG` says,
/// and a failure to print it never stops the server.
fn greet(greeting: &Greeting<'_>) {
    use std::io::Write as _;
    let mut out = std::io::stdout().lock();
    for line in greeting_lines(greeting) {
        let _ = writeln!(out, "{line}");
    }
    let _ = out.flush();
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sigterm) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sigterm.recv().await;
        } else {
            std::future::pending::<()>().await;
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }

    tracing::info!("Shutdown signal received; draining FailureMode server");
}

#[cfg(test)]
mod tests {
    use super::*;

    fn greeting(hub: bool, listening_on: &str, key: KeyAdvice) -> Vec<String> {
        greeting_lines(&Greeting {
            hub,
            listening_on: listening_on.parse().unwrap(),
            dashboard_url: None,
            key,
        })
    }

    #[test]
    fn a_started_companion_says_what_to_open() {
        assert_eq!(
            greeting(false, "127.0.0.1:4318", KeyAdvice::NoKeyNeeded),
            ["FailureMode is running. Open http://127.0.0.1:4318"]
        );
        // Listening on every address is opened, on this computer, at the loopback address.
        assert_eq!(address_to_open("0.0.0.0:4318".parse().unwrap()), "http://127.0.0.1:4318");
        assert_eq!(address_to_open("[::]:4318".parse().unwrap()), "http://[::1]:4318");
        assert_eq!(address_to_open("192.168.1.20:4318".parse().unwrap()), "http://192.168.1.20:4318");
    }

    #[test]
    fn a_new_hub_shows_the_key_it_made_and_says_to_copy_it_now() {
        let made = KeyAdvice::from_bootstrap(true, true, Some("fm_live_0123456789abcdef"), false);
        let lines = greeting(true, "0.0.0.0:4319", made);
        assert_eq!(lines[0], "The FailureMode hub is running. Open http://127.0.0.1:4319");
        assert_eq!(lines[1], "From another computer, use this computer's address and port 4319.");
        assert!(lines.contains(
            &"This is your admin key. Copy it now: it is shown only this once, and it cannot be shown again."
                .to_string()
        ));
        let shown: Vec<&String> = lines.iter().filter(|l| l.contains("fm_live_")).collect();
        assert_eq!(shown, [&"    fm_live_0123456789abcdef".to_string()], "the key is on one line, once");
        assert!(lines.last().unwrap().contains("Create keys for your team in the dashboard under Access."));
    }

    #[test]
    fn a_hub_started_again_shows_no_key_and_says_how_to_get_back_in() {
        // A later start: keys exist, nothing was made, nothing was given.
        let later = KeyAdvice::from_bootstrap(true, true, None, false);
        assert_eq!(later, KeyAdvice::MadeEarlier);
        let lines = greeting(true, "127.0.0.1:4319", later);
        assert_eq!(lines[0], "The FailureMode hub is running. Open http://127.0.0.1:4319");
        assert!(lines.iter().all(|l| !l.contains("fm_live_")), "{lines:?}");
        assert!(lines[1].starts_with("Sign in with an API key. The first admin key was shown once"));
        assert!(lines[1].contains("FAILUREMODE_ADMIN_KEY set to a new key of 20 characters or more"));

        // Started with a key of the person's own: it is theirs already and is never printed.
        let given = KeyAdvice::from_bootstrap(true, true, None, true);
        let lines = greeting(true, "127.0.0.1:4319", given);
        assert_eq!(
            lines[1],
            "Sign in with the admin key you started it with. Create keys for your team in the dashboard under Access."
        );

        let open = KeyAdvice::from_bootstrap(true, false, None, false);
        assert_eq!(
            greeting(true, "127.0.0.1:4319", open)[1],
            "It was started with --no-auth, so it takes requests without an API key."
        );
        // A companion that asks for no key says nothing about keys.
        assert_eq!(KeyAdvice::from_bootstrap(false, false, None, true), KeyAdvice::NoKeyNeeded);
    }

    #[test]
    fn a_dashboard_address_that_was_set_is_the_one_to_open() {
        let lines = greeting_lines(&Greeting {
            hub: true,
            listening_on: "0.0.0.0:4319".parse().unwrap(),
            dashboard_url: Some("https://failuremode.example.com/"),
            key: KeyAdvice::Given,
        });
        assert_eq!(lines[0], "The FailureMode hub is running. Open https://failuremode.example.com");
        assert_eq!(lines.len(), 2);
    }
}
