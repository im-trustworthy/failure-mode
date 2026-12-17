//! Opening the dashboard in a browser: `failuremode open` and `failuremode local --open`.
//!
//! The address is never assumed. For this computer it is the one given with `--server`, or
//! the one the background service was installed on, or the default. For the team hub it is
//! the one this computer sends its runs to. Something must answer there before a browser is
//! opened, so a person is never shown a page that cannot load.
//!
//! The browser is reached only through [`Browser`], so a test hands in a stand-in and no
//! window opens.

use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

use crate::lifecycle::{
    companion_url, local_command_for, probe_companion, read_config_file, Locations,
};

/// Where a companion listens when nobody chose another address.
pub const DEFAULT_COMPANION_URL: &str = "http://127.0.0.1:4318";

// ---------------------------------------------------------------------------------------
// What to open
// ---------------------------------------------------------------------------------------

/// The page of the dashboard a person asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// The first page.
    Home,
    /// The Inbox: every problem found, once each.
    Inbox,
    /// One run, by its ID.
    Run(String),
    /// One issue, by its ID such as `FM-83BD57B5`.
    Issue(String),
}

/// A run ID is 36 characters and an issue ID at most 19. Nothing longer is looked at.
const MAX_TARGET_LENGTH: usize = 36;

/// What the `open_dashboard` tool answers to a `target` it does not open.
pub const TARGET_REFUSED: &str = "Refused: `target` must be `inbox`, a run ID, or an issue ID such as FM-83BD57B5. Leave it out to open the dashboard on its first page. This tool opens only FailureMode's own dashboard: it takes no address, host, port, path or query. Nothing was opened.";

/// What the `open_dashboard` tool answers to an argument it does not have.
pub const ARGUMENT_REFUSED: &str = "Refused: open_dashboard takes only `target` (text) and `hub` (true or false). It opens only FailureMode's own dashboard: it takes no address, host, port, path or query. Nothing was opened.";

fn is_run_id(value: &str) -> bool {
    let parts: Vec<&str> = value.split('-').collect();
    let lengths = [8, 4, 4, 4, 12];
    parts.len() == lengths.len()
        && parts
            .iter()
            .zip(lengths)
            .all(|(part, len)| part.len() == len && part.chars().all(|c| c.is_ascii_hexdigit()))
}

fn is_issue_id(value: &str) -> bool {
    let Some(rest) = value
        .strip_prefix("FM-")
        .or_else(|| value.strip_prefix("fm-"))
        .or_else(|| value.strip_prefix("Fm-"))
        .or_else(|| value.strip_prefix("fM-"))
    else {
        return false;
    };
    (6..=16).contains(&rest.len()) && rest.chars().all(|c| c.is_ascii_hexdigit())
}

impl Target {
    /// Reads what was typed after `failuremode open`. The IDs are the ones the dashboard's
    /// own **Copy link** buttons use.
    pub fn parse(raw: Option<&str>) -> Result<Self, String> {
        let Some(value) = raw.map(str::trim).filter(|value| !value.is_empty()) else {
            return Ok(Self::Home);
        };
        if value.eq_ignore_ascii_case("inbox") {
            Ok(Self::Inbox)
        } else if is_run_id(value) {
            Ok(Self::Run(value.to_ascii_lowercase()))
        } else if is_issue_id(value) {
            Ok(Self::Issue(value.to_ascii_uppercase()))
        } else {
            Err(format!(
                "`{value}` is not something FailureMode can open. Use `inbox`, a run ID, or an issue ID such as FM-83BD57B5. With nothing after `open`, the dashboard opens on its first page."
            ))
        }
    }

    /// Reads the `target` an assistant gave the `open_dashboard` tool. It is the same reading
    /// as [`Target::parse`], with nothing forgiven: no spaces around the value and nothing
    /// longer than an ID. The refusal never repeats what was sent.
    pub fn parse_exact(value: &str) -> Result<Self, String> {
        if value.len() > MAX_TARGET_LENGTH || value != value.trim() {
            return Err(TARGET_REFUSED.to_string());
        }
        Self::parse(Some(value)).map_err(|_| TARGET_REFUSED.to_string())
    }

    /// The full address of this page on the dashboard at `base`.
    pub fn url(&self, base: &str) -> String {
        let base = base.trim().trim_end_matches('/');
        match self {
            Self::Home => format!("{base}/"),
            Self::Inbox => format!("{base}/?view=issues"),
            Self::Run(id) => format!("{base}/?run={id}"),
            Self::Issue(id) => format!("{base}/?issue={id}"),
        }
    }

    fn name(&self, hub: bool) -> String {
        let place = if hub { "your team hub" } else { "the FailureMode dashboard" };
        match self {
            Self::Home => place.to_string(),
            Self::Inbox if hub => "the Inbox on your team hub".to_string(),
            Self::Inbox => "the Inbox".to_string(),
            Self::Run(id) if hub => format!("run {id} on your team hub"),
            Self::Run(id) => format!("run {id}"),
            Self::Issue(id) if hub => format!("issue {id} on your team hub"),
            Self::Issue(id) => format!("issue {id}"),
        }
    }
}

// ---------------------------------------------------------------------------------------
// Where the background service was installed
// ---------------------------------------------------------------------------------------

/// What the background service's own file says about where it runs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ServiceSettings {
    /// The address the service listens on, when the file names a port.
    pub address: Option<String>,
    /// The hub given with `failuremode install --sync-to`, as written.
    pub sync_to: Option<String>,
}

fn xml_unescape(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

/// The words of the command a service file starts: the `<string>` entries of a launchd
/// file, or the `ExecStart=` line of a systemd unit.
fn service_arguments(content: &str) -> Vec<String> {
    if content.contains("<string>") {
        let mut arguments = Vec::new();
        let mut rest = content;
        while let Some(start) = rest.find("<string>") {
            let after = &rest[start + "<string>".len()..];
            let Some(end) = after.find("</string>") else {
                break;
            };
            arguments.push(xml_unescape(&after[..end]));
            rest = &after[end + "</string>".len()..];
        }
        return arguments;
    }
    content
        .lines()
        .find_map(|line| line.trim().strip_prefix("ExecStart="))
        .map(|command| command.split_whitespace().map(str::to_string).collect())
        .unwrap_or_default()
}

/// Reads the settings out of the text of a service file.
pub fn service_settings_from(content: &str) -> ServiceSettings {
    let arguments = service_arguments(content);
    let after = |flag: &str| {
        arguments
            .iter()
            .position(|argument| argument == flag)
            .and_then(|index| arguments.get(index + 1))
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
    };
    let address = after("--port")
        .and_then(|port| port.parse::<u16>().ok())
        .map(|port| companion_url(after("--host").as_deref().unwrap_or("127.0.0.1"), port));
    ServiceSettings {
        address,
        sync_to: after("--sync-to"),
    }
}

/// Reads the service file written by `failuremode install`. A file that is missing or
/// cannot be read gives no settings, and the defaults are used.
pub fn read_service_settings(service_file: &Path) -> ServiceSettings {
    fs::read_to_string(service_file)
        .map(|content| service_settings_from(&content))
        .unwrap_or_default()
}

/// The addresses to look for this computer's companion at, in order. An address given by
/// the person is the only one tried. Otherwise the installed service's address comes first,
/// then the default.
pub fn companion_candidates(explicit: Option<&str>, service: &ServiceSettings) -> Vec<String> {
    let tidy = |url: &str| url.trim().trim_end_matches('/').to_string();
    if let Some(url) = explicit.map(tidy).filter(|url| !url.is_empty()) {
        return vec![url];
    }
    let mut candidates = Vec::new();
    if let Some(address) = service.address.as_deref().map(tidy) {
        candidates.push(address);
    }
    if !candidates.iter().any(|url| url == DEFAULT_COMPANION_URL) {
        candidates.push(DEFAULT_COMPANION_URL.to_string());
    }
    candidates
}

// ---------------------------------------------------------------------------------------
// Where the team hub is
// ---------------------------------------------------------------------------------------

/// The address of a hub's dashboard: the scheme, host and port of the address runs are
/// sent to, with any user name, password, path or query left out. `None` when the address
/// is not a web address.
pub fn hub_dashboard_address(raw: &str) -> Option<String> {
    let url = reqwest::Url::parse(raw.trim()).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    let host = url.host_str()?;
    Some(match url.port() {
        Some(port) => format!("{}://{host}:{port}", url.scheme()),
        None => format!("{}://{host}", url.scheme()),
    })
}

/// What this computer knows about its team hub.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HubLookup {
    /// A hub is set up, and its dashboard is at this address.
    Found(String),
    /// No hub is named anywhere.
    NotSetUp,
    /// A hub is named, but in a way that cannot be opened. The text says where and why.
    Unreadable(String),
}

/// The values, read from outside, that can name the hub.
#[derive(Debug, Clone, Default)]
pub struct HubSources {
    /// `FAILUREMODE_SYNC_TO`, when set.
    pub sync_to_env: Option<String>,
    /// `FM_HUB_URL`, when set.
    pub hub_url_env: Option<String>,
}

/// Finds the hub this computer sends its runs to, looking where a companion looks: the
/// address the background service was installed with, then `FAILUREMODE_SYNC_TO`, then
/// `FM_HUB_URL`, then `hub_url` in `config.toml`.
pub fn find_hub(locations: &Locations, service: &ServiceSettings, sources: &HubSources) -> HubLookup {
    let given = |value: &Option<String>| {
        value
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    };
    let config_file = locations.config_file();
    let config_shown = locations.show(&config_file);
    let from_config = match read_config_file(&config_file) {
        Ok(config) => Ok(config.and_then(|config| given(&config.hub_url))),
        Err(why) => Err(why),
    };

    let named = [
        (given(&service.sync_to), "the background service".to_string()),
        (given(&sources.sync_to_env), "FAILUREMODE_SYNC_TO".to_string()),
        (given(&sources.hub_url_env), "FM_HUB_URL".to_string()),
        (from_config.clone().unwrap_or(None), config_shown.clone()),
    ]
    .into_iter()
    .find_map(|(value, place)| value.map(|value| (value, place)));

    match (named, from_config) {
        (Some((raw, place)), _) => match hub_dashboard_address(&raw) {
            Some(address) => HubLookup::Found(address),
            None => HubLookup::Unreadable(format!(
                "The team hub address set in {place} is not a web address"
            )),
        },
        (None, Err(why)) => HubLookup::Unreadable(format!(
            "{config_shown} was skipped because {why}"
        )),
        (None, Ok(_)) => HubLookup::NotSetUp,
    }
}

// ---------------------------------------------------------------------------------------
// The browser
// ---------------------------------------------------------------------------------------

/// The only door to a browser. The real one starts the system's own opener; a test hands in
/// one that writes down what it was asked to open.
pub trait Browser: Send + Sync {
    fn open(&self, url: &str) -> Result<(), String>;
}

/// Opens an address with the system's default browser: `open` on macOS, `xdg-open` on
/// Linux. When `program` is set, that program is run with the address instead.
#[derive(Debug, Clone, Default)]
pub struct SystemBrowser {
    pub program: Option<String>,
}

impl Browser for SystemBrowser {
    fn open(&self, url: &str) -> Result<(), String> {
        let program = match self.program.as_deref().map(str::trim) {
            Some(program) if !program.is_empty() => program,
            _ if cfg!(target_os = "macos") => "open",
            _ => "xdg-open",
        };
        let status = Command::new(program)
            .arg(url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map_err(|err| format!("`{program}` could not be run ({err})"))?;
        if status.success() {
            Ok(())
        } else {
            Err(format!("`{program}` did not open it ({status})"))
        }
    }
}

/// Why no browser can be opened from here, when that is so: a remote session, or a Linux
/// session with no screen. `get` reads an environment variable.
pub fn no_browser_reason(get: impl Fn(&str) -> Option<String>, macos: bool) -> Option<&'static str> {
    let set = |name: &str| get(name).is_some_and(|value| !value.trim().is_empty());
    if set("SSH_CONNECTION") || set("SSH_TTY") || set("SSH_CLIENT") {
        return Some("this is a remote session");
    }
    if !macos && !set("DISPLAY") && !set("WAYLAND_DISPLAY") {
        return Some("this session has no screen");
    }
    None
}

/// [`no_browser_reason`] for the session this program runs in.
pub fn no_browser_reason_here() -> Option<&'static str> {
    no_browser_reason(|name| std::env::var(name).ok(), cfg!(target_os = "macos"))
}

/// Opens `url`, or says why it was not opened and where it is. Returns whether a browser
/// was opened and the lines to show the person.
pub fn show_in_browser(
    url: &str,
    what: &str,
    browser: &dyn Browser,
    no_browser: Option<&str>,
) -> (bool, Vec<String>) {
    let why_not = match no_browser {
        Some(reason) => reason.to_string(),
        None => match browser.open(url) {
            Ok(()) => return (true, vec![format!("Opened {what} in your browser: {url}")]),
            Err(why) => why,
        },
    };
    (
        false,
        vec![
            format!("No browser was opened, because {why_not}."),
            format!("To see {what}, open this address in a browser: {url}"),
        ],
    )
}

// ---------------------------------------------------------------------------------------
// failuremode open
// ---------------------------------------------------------------------------------------

/// What `failuremode open` was asked to do, and what it needs to know from the outside.
pub struct OpenRequest<'a> {
    pub locations: &'a Locations,
    pub target: Target,
    /// Open the team hub instead of this computer's dashboard.
    pub hub: bool,
    /// Print the address and open nothing.
    pub print_only: bool,
    /// The address given with `--server` or `FAILUREMODE_URL`.
    pub server: Option<&'a str>,
    pub hub_sources: HubSources,
    /// Why no browser can be opened here, when that is so.
    pub no_browser: Option<&'a str>,
}

/// What `failuremode open` found and did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenOutcome {
    /// True when the page was opened, or its address was printed and something answers there.
    pub ok: bool,
    /// The address of the page, when one could be worked out.
    pub url: Option<String>,
    /// True when a browser was asked to open the page.
    pub opened: bool,
    /// What to print. With `--print` this is the address and nothing else.
    pub stdout: Vec<String>,
    /// What to say beside it, such as that nothing answers at the address.
    pub stderr: Vec<String>,
}

const BACK_TO_THIS_COMPUTER: &str = "To open this computer's own dashboard: failuremode open";

/// Whether anything answers web requests at `url`. A hub can be far away, so this waits
/// longer than the check of a companion on this computer.
async fn answers_at(url: &str) -> bool {
    let Ok(client) = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .connect_timeout(Duration::from_secs(4))
        .build()
    else {
        return false;
    };
    client.get(format!("{url}/healthz")).send().await.is_ok()
}

/// Finds the dashboard, checks that it answers, and opens it or prints its address.
pub async fn open_dashboard(request: OpenRequest<'_>, browser: &dyn Browser) -> OpenOutcome {
    let service = read_service_settings(&request.locations.service_file);
    let mut outcome = OpenOutcome {
        ok: false,
        url: None,
        opened: false,
        stdout: Vec::new(),
        stderr: Vec::new(),
    };

    // 1. Find the address, and whether anything answers there.
    let (base, problem) = if request.hub {
        match find_hub(request.locations, &service, &request.hub_sources) {
            HubLookup::Found(address) => {
                let problem = (!answers_at(&address).await).then(|| {
                    vec![
                        format!(
                            "The team hub at {address} does not answer from this computer, so nothing was opened."
                        ),
                        "Check that you are on your team's network or VPN.".to_string(),
                        BACK_TO_THIS_COMPUTER.to_string(),
                    ]
                });
                (address, problem)
            }
            HubLookup::NotSetUp => {
                outcome.stderr = vec![
                    "No team hub is set up on this computer, so there is nothing to open."
                        .to_string(),
                    BACK_TO_THIS_COMPUTER.to_string(),
                ];
                return outcome;
            }
            HubLookup::Unreadable(why) => {
                outcome.stderr = vec![
                    format!("{why}, so the team hub could not be opened."),
                    BACK_TO_THIS_COMPUTER.to_string(),
                ];
                return outcome;
            }
        }
    } else {
        let candidates = companion_candidates(request.server, &service);
        let mut found = None;
        let mut something_else = None;
        for candidate in &candidates {
            let probe = probe_companion(candidate).await;
            if probe.running {
                found = Some(candidate.clone());
                break;
            }
            if probe.answers && something_else.is_none() {
                something_else = Some(candidate.clone());
            }
        }
        match found {
            Some(address) => (address, None),
            None => {
                let address = candidates[0].clone();
                let start = if request.locations.service_file.exists() {
                    "failuremode start".to_string()
                } else {
                    local_command_for(&address)
                };
                // Another program holds the address, so starting FailureMode there would
                // fail. `status` says what is where and what to do.
                let problem = match something_else {
                    Some(other) => vec![
                        format!(
                            "Something answers at {other}, but it is not FailureMode, so there is no dashboard to open."
                        ),
                        "To see what is running: failuremode status".to_string(),
                    ],
                    None => vec![
                        format!(
                            "FailureMode is not running on this computer, so there is no dashboard to open (nothing answers at {address})."
                        ),
                        format!("To start it: {start}"),
                    ],
                };
                (address, Some(problem))
            }
        }
    };

    let url = request.target.url(&base);
    outcome.url = Some(url.clone());

    // 2. Print it, or open it.
    if request.print_only {
        outcome.stdout = vec![url];
        outcome.ok = problem.is_none();
        outcome.stderr = problem.unwrap_or_default();
        return outcome;
    }
    if let Some(problem) = problem {
        outcome.stderr = problem;
        return outcome;
    }
    let what = request.target.name(request.hub);
    let (opened, mut lines) = show_in_browser(&url, &what, browser, request.no_browser);
    if request.hub {
        lines.push(BACK_TO_THIS_COMPUTER.to_string());
    }
    outcome.opened = opened;
    outcome.ok = true;
    outcome.stdout = lines;
    outcome
}

/// The line other commands end with, so a person who has just started FailureMode knows how
/// to see it. On the default address the command needs nothing after it.
pub fn open_hint(server_url: &str) -> String {
    let url = server_url.trim().trim_end_matches('/');
    if url == DEFAULT_COMPANION_URL || url == "http://localhost:4318" {
        "To open the dashboard: failuremode open".to_string()
    } else {
        format!("To open the dashboard: failuremode open --server {url}")
    }
}

// ---------------------------------------------------------------------------------------
// The open_dashboard tool of the tool server
// ---------------------------------------------------------------------------------------

/// The address `failuremode mcp` was started with, as the `open_dashboard` tool uses it.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ToolServerAddress {
    /// The default: look where the background service was installed, then at the default,
    /// as `failuremode open` does with no `--server`.
    WhereInstalled,
    /// Another address: the only one tried, as with `failuremode open --server`. Any user
    /// name, password, path or query it had is left out.
    At(String),
    /// Not a web address, so there is nothing to open.
    Unreadable,
}

/// Everything the `open_dashboard` tool works from. All of it comes from how the tool
/// server was started and from this computer's own files. A tool call can choose a page of
/// the dashboard and nothing else: no part of the address comes from the caller.
pub struct DashboardOpener {
    locations: Locations,
    server: ToolServerAddress,
    hub_sources: HubSources,
    no_browser: Option<String>,
    browser: Box<dyn Browser>,
}

const OPENED_WHERE: &str = "The browser is on the computer the tool server runs on. If the person is at another computer, give them the address.";
const HUB_BACK_TO_THIS_COMPUTER: &str = "To open this computer's own dashboard, call open_dashboard without `hub`.";

impl DashboardOpener {
    /// `server` is the address the tool server was started with (`failuremode mcp --server`).
    /// With no remote session and a screen assumed, and no hub named from outside: see
    /// [`DashboardOpener::for_this_session`] for the one `failuremode mcp` uses.
    pub fn new(locations: Locations, server: &str, browser: Box<dyn Browser>) -> Self {
        let tidy = server.trim().trim_end_matches('/');
        let server = if tidy == DEFAULT_COMPANION_URL {
            ToolServerAddress::WhereInstalled
        } else {
            match hub_dashboard_address(tidy) {
                Some(address) => ToolServerAddress::At(address),
                None => ToolServerAddress::Unreadable,
            }
        };
        Self {
            locations,
            server,
            hub_sources: HubSources::default(),
            no_browser: None,
            browser,
        }
    }

    /// The opener for the session this program runs in: the hub is looked for where
    /// `failuremode open --hub` looks, and a remote session or one with no screen opens
    /// nothing. `open_with` replaces the system's browser opener, for tests.
    pub fn for_this_session(locations: Locations, server: &str, open_with: Option<String>) -> Self {
        Self::new(locations, server, Box::new(SystemBrowser { program: open_with }))
            .with_hub_sources(HubSources {
                sync_to_env: std::env::var("FAILUREMODE_SYNC_TO").ok(),
                hub_url_env: std::env::var("FM_HUB_URL").ok(),
            })
            .with_no_browser(no_browser_reason_here().map(str::to_string))
    }

    /// The values from outside that can name the team hub.
    pub fn with_hub_sources(mut self, sources: HubSources) -> Self {
        self.hub_sources = sources;
        self
    }

    /// Why no browser can be opened here, when that is so.
    pub fn with_no_browser(mut self, reason: Option<String>) -> Self {
        self.no_browser = reason;
        self
    }

    /// Runs the `open_dashboard` tool. `Err` is a refusal: the arguments asked for something
    /// this tool does not do, and nothing was looked for or opened. `Ok` always carries
    /// `opened` (whether a browser was asked to open the page), `address` (the page, or null
    /// when there is none) and `in_words`.
    pub async fn open_for_assistant(&self, args: &serde_json::Value) -> Result<serde_json::Value, String> {
        let (target, hub) = tool_arguments(args)?;
        let server = match (&self.server, hub) {
            (ToolServerAddress::Unreadable, false) => {
                return Ok(serde_json::json!({
                    "opened": false,
                    "address": null,
                    "in_words": "The address this tool server was started with is not a web address, so there is no dashboard to open. Nothing was opened. Start the tool server with `--server` set to the address FailureMode listens on, such as http://127.0.0.1:4318.",
                }));
            }
            (ToolServerAddress::At(address), false) => Some(address.as_str()),
            _ => None,
        };
        let outcome = open_dashboard(
            OpenRequest {
                locations: &self.locations,
                target,
                hub,
                print_only: false,
                server,
                hub_sources: self.hub_sources.clone(),
                no_browser: self.no_browser.as_deref(),
            },
            self.browser.as_ref(),
        )
        .await;

        let mut lines: Vec<String> = outcome
            .stdout
            .into_iter()
            .chain(outcome.stderr)
            .filter(|line| line != BACK_TO_THIS_COMPUTER)
            .collect();
        if outcome.opened {
            lines.push(OPENED_WHERE.to_string());
        } else if !lines.iter().any(|line| line.contains("was opened")) {
            lines.push("Nothing was opened.".to_string());
        }
        if hub {
            lines.push(HUB_BACK_TO_THIS_COMPUTER.to_string());
        }
        Ok(serde_json::json!({
            "opened": outcome.opened,
            "address": outcome.url,
            "in_words": lines.join(" "),
        }))
    }
}

/// Reads the arguments of the `open_dashboard` tool: the page, and whether the team hub was
/// asked for. Anything that is not one of the two arguments, in the shape each has, is
/// refused before anything is looked at.
pub fn tool_arguments(args: &serde_json::Value) -> Result<(Target, bool), String> {
    use serde_json::Value;
    let empty = serde_json::Map::new();
    let args = match args {
        Value::Null => &empty,
        Value::Object(map) => map,
        _ => return Err(ARGUMENT_REFUSED.to_string()),
    };
    if args.keys().any(|key| key != "target" && key != "hub") {
        return Err(ARGUMENT_REFUSED.to_string());
    }
    let target = match args.get("target") {
        None | Some(Value::Null) => Target::Home,
        Some(Value::String(value)) => Target::parse_exact(value)?,
        Some(_) => return Err(TARGET_REFUSED.to_string()),
    };
    let hub = match args.get("hub") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(hub)) => *hub,
        Some(_) => return Err(ARGUMENT_REFUSED.to_string()),
    };
    Ok((target, hub))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_was_typed_becomes_the_page_the_copy_link_buttons_use() {
        let base = "http://127.0.0.1:4318/";
        assert_eq!(Target::parse(None).unwrap().url(base), "http://127.0.0.1:4318/");
        assert_eq!(Target::parse(Some("  ")).unwrap(), Target::Home);
        assert_eq!(
            Target::parse(Some("Inbox")).unwrap().url(base),
            "http://127.0.0.1:4318/?view=issues"
        );
        assert_eq!(
            Target::parse(Some("fm-83bd57b5")).unwrap().url(base),
            "http://127.0.0.1:4318/?issue=FM-83BD57B5"
        );
        assert_eq!(
            Target::parse(Some("0B6F1C2A-1111-2222-3333-444455556666")).unwrap().url(base),
            "http://127.0.0.1:4318/?run=0b6f1c2a-1111-2222-3333-444455556666"
        );
    }

    #[test]
    fn anything_else_is_refused_with_what_can_be_opened() {
        for wrong in ["settings", "FM-12", "FM-XYZ12345", "0b6f1c2a-1111-2222-3333", "?run=1", "a b"] {
            let said = Target::parse(Some(wrong)).unwrap_err();
            assert!(said.contains("`inbox`, a run ID, or an issue ID"), "{said}");
        }
    }

    const PLIST: &str = r#"<plist version="1.0"><dict>
    <key>ProgramArguments</key>
    <array>
        <string>/opt/bin/failuremode</string>
        <string>local</string>
        <string>--host</string>
        <string>127.0.0.1</string>
        <string>--port</string>
        <string>4400</string>
        <string>--db</string>
        <string>/data/state.db</string>
        <string>--sync-to</string>
        <string>https://hub.example.com:8443/?a=1&amp;b=2</string>
    </array>
</dict></plist>"#;

    const UNIT: &str = "[Service]\nType=simple\nExecStart=/opt/bin/failuremode local --host 0.0.0.0 --port 4401 --db /data/state.db --sync-to http://hub.internal:4319\nRestart=always\n";

    #[test]
    fn the_service_file_says_where_the_service_listens() {
        let launchd = service_settings_from(PLIST);
        assert_eq!(launchd.address.as_deref(), Some("http://127.0.0.1:4400"));
        assert_eq!(launchd.sync_to.as_deref(), Some("https://hub.example.com:8443/?a=1&b=2"));

        // A service that listens on every address is opened, on this computer, at loopback.
        let systemd = service_settings_from(UNIT);
        assert_eq!(systemd.address.as_deref(), Some("http://127.0.0.1:4401"));
        assert_eq!(systemd.sync_to.as_deref(), Some("http://hub.internal:4319"));

        assert_eq!(service_settings_from("not a service file"), ServiceSettings::default());
        assert_eq!(
            read_service_settings(Path::new("/nonexistent/failuremode.service")),
            ServiceSettings::default()
        );
    }

    #[test]
    fn the_installed_port_is_tried_before_the_default_and_a_given_address_alone() {
        let none = ServiceSettings::default();
        assert_eq!(companion_candidates(None, &none), [DEFAULT_COMPANION_URL]);

        let moved = service_settings_from(PLIST);
        assert_eq!(
            companion_candidates(None, &moved),
            ["http://127.0.0.1:4400", DEFAULT_COMPANION_URL]
        );
        assert_eq!(
            companion_candidates(Some("http://127.0.0.1:4500/"), &moved),
            ["http://127.0.0.1:4500"]
        );
        // An empty FAILUREMODE_URL is the same as none.
        assert_eq!(companion_candidates(Some(" "), &none), [DEFAULT_COMPANION_URL]);
    }

    #[test]
    fn a_hub_address_is_opened_without_its_secrets() {
        assert_eq!(
            hub_dashboard_address("https://user:pass@hub.example.com:8443/path?key=abc").as_deref(),
            Some("https://hub.example.com:8443")
        );
        assert_eq!(
            hub_dashboard_address(" http://hub.internal ").as_deref(),
            Some("http://hub.internal")
        );
        assert_eq!(hub_dashboard_address("javascript:alert(1)"), None);
        assert_eq!(hub_dashboard_address("hub.internal:4319"), None);
        assert_eq!(hub_dashboard_address(""), None);
    }

    #[test]
    fn the_hub_is_looked_for_where_a_companion_looks() {
        let home = std::env::temp_dir().join(format!("fm-open-hub-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&home).unwrap();
        let locations = Locations::under_home(&home);
        let none = ServiceSettings::default();
        let no_env = HubSources::default();
        assert_eq!(find_hub(&locations, &none, &no_env), HubLookup::NotSetUp);

        fs::create_dir_all(&locations.config_dir).unwrap();
        fs::write(locations.config_file(), "hub_url = \"https://file.example.com:8443/\"\n").unwrap();
        assert_eq!(
            find_hub(&locations, &none, &no_env),
            HubLookup::Found("https://file.example.com:8443".to_string())
        );

        let env = HubSources {
            sync_to_env: None,
            hub_url_env: Some("http://env.example.com:4319".to_string()),
        };
        assert_eq!(
            find_hub(&locations, &none, &env),
            HubLookup::Found("http://env.example.com:4319".to_string())
        );
        let both = HubSources {
            sync_to_env: Some("http://flag.example.com:4319".to_string()),
            ..env
        };
        assert_eq!(
            find_hub(&locations, &none, &both),
            HubLookup::Found("http://flag.example.com:4319".to_string())
        );
        assert_eq!(
            find_hub(&locations, &service_settings_from(UNIT), &both),
            HubLookup::Found("http://hub.internal:4319".to_string())
        );

        // A hub address that is not a web address is named, never opened.
        fs::write(locations.config_file(), "hub_url = \"hub.internal\"\n").unwrap();
        let HubLookup::Unreadable(why) = find_hub(&locations, &none, &no_env) else {
            panic!("expected the address to be refused");
        };
        assert_eq!(
            why,
            "The team hub address set in ~/.config/failuremode/config.toml is not a web address"
        );

        fs::write(locations.config_file(), "hub_url = [broken").unwrap();
        let HubLookup::Unreadable(why) = find_hub(&locations, &none, &no_env) else {
            panic!("expected the file to be reported");
        };
        assert!(why.starts_with("~/.config/failuremode/config.toml was skipped because it is not valid TOML"), "{why}");
        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn a_remote_session_or_a_session_with_no_screen_has_no_browser() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |name: &str| {
                pairs
                    .iter()
                    .find(|(key, _)| *key == name)
                    .map(|(_, value)| value.to_string())
            }
        };
        assert_eq!(no_browser_reason(env(&[]), true), None);
        assert_eq!(
            no_browser_reason(env(&[("SSH_CONNECTION", "10.0.0.1 1 10.0.0.2 22")]), true),
            Some("this is a remote session")
        );
        assert_eq!(
            no_browser_reason(env(&[("SSH_TTY", "/dev/pts/0"), ("DISPLAY", ":0")]), false),
            Some("this is a remote session")
        );
        assert_eq!(no_browser_reason(env(&[]), false), Some("this session has no screen"));
        assert_eq!(no_browser_reason(env(&[("DISPLAY", " ")]), false), Some("this session has no screen"));
        assert_eq!(no_browser_reason(env(&[("DISPLAY", ":0")]), false), None);
        assert_eq!(no_browser_reason(env(&[("WAYLAND_DISPLAY", "wayland-0")]), false), None);
    }

    struct Refuses;
    impl Browser for Refuses {
        fn open(&self, _url: &str) -> Result<(), String> {
            Err("`xdg-open` could not be run (No such file or directory)".to_string())
        }
    }

    #[test]
    fn a_browser_that_cannot_be_started_leaves_the_address_to_open_by_hand() {
        let (opened, lines) = show_in_browser("http://127.0.0.1:4318/", "the FailureMode dashboard", &Refuses, None);
        assert!(!opened);
        assert_eq!(
            lines,
            [
                "No browser was opened, because `xdg-open` could not be run (No such file or directory).",
                "To see the FailureMode dashboard, open this address in a browser: http://127.0.0.1:4318/",
            ]
        );
    }

    #[test]
    fn the_tool_reads_a_target_as_the_command_does_and_forgives_nothing() {
        use serde_json::json;
        let base = "http://127.0.0.1:4870";
        let page = |args: serde_json::Value| tool_arguments(&args).map(|(target, hub)| (target.url(base), hub));

        assert_eq!(page(json!({})).unwrap(), (format!("{base}/"), false));
        assert_eq!(page(serde_json::Value::Null).unwrap(), (format!("{base}/"), false));
        assert_eq!(page(json!({ "target": null, "hub": null })).unwrap(), (format!("{base}/"), false));
        assert_eq!(page(json!({ "target": "" })).unwrap(), (format!("{base}/"), false));
        assert_eq!(page(json!({ "target": "inbox" })).unwrap(), (format!("{base}/?view=issues"), false));
        assert_eq!(page(json!({ "target": "Inbox", "hub": true })).unwrap(), (format!("{base}/?view=issues"), true));
        assert_eq!(
            page(json!({ "target": "fm-83bd57b5" })).unwrap(),
            (format!("{base}/?issue=FM-83BD57B5"), false)
        );
        assert_eq!(
            page(json!({ "target": "0B6F1C2A-1111-2222-3333-444455556666" })).unwrap(),
            (format!("{base}/?run=0b6f1c2a-1111-2222-3333-444455556666"), false)
        );

        // Every value the tool takes is one the command takes, and gives the same page.
        for same in ["inbox", "FM-83BD57B5", "0b6f1c2a-1111-2222-3333-444455556666"] {
            assert_eq!(Target::parse_exact(same), Target::parse(Some(same)));
        }

        for wrong in [
            json!({ "target": " inbox" }),
            json!({ "target": "inbox\n" }),
            json!({ "target": "\u{a0}inbox" }),
            json!({ "target": "   " }),
            json!({ "target": 7 }),
            json!({ "target": ["inbox"] }),
            json!({ "target": { "url": "http://example.com" } }),
            json!({ "target": true }),
        ] {
            assert_eq!(tool_arguments(&wrong).unwrap_err(), TARGET_REFUSED, "{wrong}");
        }
        for wrong in [
            json!({ "url": "http://example.com" }),
            json!({ "target": "inbox", "server": "http://example.com" }),
            json!({ "host": "example.com" }),
            json!({ "port": 80 }),
            json!({ "path": "/v1/settings" }),
            json!({ "query": "x=1" }),
            json!({ "hub": "true" }),
            json!({ "hub": 1 }),
            json!({ "hub": "http://example.com" }),
            json!("http://example.com"),
            json!(["inbox"]),
        ] {
            assert_eq!(tool_arguments(&wrong).unwrap_err(), ARGUMENT_REFUSED, "{wrong}");
        }
        // A refusal never repeats what was sent.
        assert!(!TARGET_REFUSED.contains('{') && !ARGUMENT_REFUSED.contains('{'));
    }

    #[test]
    fn the_tool_server_address_is_used_as_the_command_uses_one_and_without_its_secrets() {
        let home = std::env::temp_dir().join(format!("fm-open-tool-{}", uuid::Uuid::new_v4()));
        let opener = |server: &str| DashboardOpener::new(Locations::under_home(&home), server, Box::new(Refuses)).server;
        assert_eq!(opener("http://127.0.0.1:4318"), ToolServerAddress::WhereInstalled);
        assert_eq!(opener(" http://127.0.0.1:4318/ "), ToolServerAddress::WhereInstalled);
        assert_eq!(
            opener("http://127.0.0.1:4870/"),
            ToolServerAddress::At("http://127.0.0.1:4870".to_string())
        );
        assert_eq!(
            opener("https://user:pass@hub.example.com:8443/path?key=abc#part"),
            ToolServerAddress::At("https://hub.example.com:8443".to_string())
        );
        assert_eq!(opener("javascript:alert(1)"), ToolServerAddress::Unreadable);
        assert_eq!(opener("file:///etc/passwd"), ToolServerAddress::Unreadable);
        assert_eq!(opener(""), ToolServerAddress::Unreadable);
    }

    #[test]
    fn other_commands_point_to_open_at_the_address_they_used() {
        assert_eq!(open_hint("http://127.0.0.1:4318/"), "To open the dashboard: failuremode open");
        assert_eq!(
            open_hint("http://127.0.0.1:4400"),
            "To open the dashboard: failuremode open --server http://127.0.0.1:4400"
        );
    }
}
