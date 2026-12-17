//! `failuremode update --check`: asks GitHub Releases whether a newer release exists.
//!
//! The command may say "up to date" only after it really read a release and compared the
//! two versions. When the check cannot be done (no release has been published, the release
//! list is private, the network is down, GitHub is limiting requests) it says so in one
//! plain sentence, and the caller exits with a failure code.

use std::cmp::Ordering;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

const DEFAULT_RELEASES_API: &str =
    "https://api.github.com/repos/im-trustworthy/failure-mode/releases/latest";

/// Set this to ask a different address for the latest release. Tests point it at a local
/// stand-in so they never call GitHub.
pub const RELEASES_URL_ENV: &str = "FAILUREMODE_RELEASES_URL";

/// A release that was read and compared with the running program.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseComparison {
    /// The version of the running program, without a leading `v`.
    pub current_version: String,
    /// The version of the latest release, without a leading `v`.
    pub latest_version: String,
    /// The release page.
    pub release_url: Option<String>,
    /// The download for this computer (`failuremode-<target>.tar.gz`), when the release has one.
    pub asset_url: Option<String>,
}

/// Why the check could not be done.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckFailure {
    /// The release server answered "not found": nothing has been published yet, or the
    /// release list is private. GitHub gives the same answer for both.
    NoReleaseFound,
    /// The release server refused to show the release list.
    Private { http_status: u16 },
    /// The release server is limiting requests from this network.
    RateLimited { try_again_in_minutes: Option<u64> },
    /// The release server could not be reached. The text is a few plain words.
    Network { reason: String },
    /// The release server answered with an error of its own.
    ServerError { http_status: u16 },
    /// The answer did not name a release version.
    Unreadable,
}

impl CheckFailure {
    /// One plain sentence for the person who ran the command.
    pub fn sentence(&self) -> String {
        let why = match self {
            Self::NoReleaseFound => {
                "no public release was found (none has been published yet, or the release list is private)".to_string()
            }
            Self::Private { http_status } => format!(
                "the release list is private or needs a sign-in (the server answered HTTP {http_status})"
            ),
            Self::RateLimited {
                try_again_in_minutes: Some(minutes),
            } => format!(
                "GitHub is limiting requests from this network, so try again in about {}",
                if *minutes <= 1 {
                    "a minute".to_string()
                } else {
                    format!("{minutes} minutes")
                }
            ),
            Self::RateLimited {
                try_again_in_minutes: None,
            } => "GitHub is limiting requests from this network, so try again later".to_string(),
            Self::Network { reason } => format!("the release server could not be reached ({reason})"),
            Self::ServerError { http_status } => {
                format!("the release server answered HTTP {http_status}")
            }
            Self::Unreadable => "the answer from the release server could not be read".to_string(),
        };
        format!("FailureMode could not check for updates: {why}.")
    }
}

/// What `failuremode update --check` found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum UpdateCheck {
    /// The latest release is this version.
    UpToDate(ReleaseComparison),
    /// A newer release exists and is offered.
    UpdateAvailable(ReleaseComparison),
    /// This program is newer than the latest release, for example a build from source.
    NewerThanRelease(ReleaseComparison),
    /// The newest release is a pre-release and this program is a stable version, so it is
    /// not offered.
    OnlyPreReleaseIsNewer(ReleaseComparison),
    /// The check could not be done. Nothing is known about newer releases.
    CouldNotCheck {
        current_version: String,
        failure: CheckFailure,
    },
}

impl UpdateCheck {
    /// True only when a release was read and compared.
    pub fn was_checked(&self) -> bool {
        !matches!(self, Self::CouldNotCheck { .. })
    }

    /// The lines `failuremode update` prints. The last line is the verdict.
    pub fn lines(&self) -> Vec<String> {
        let versions = |c: &ReleaseComparison| {
            vec![
                format!("Current version: v{}", c.current_version),
                format!("Latest release:  v{}", c.latest_version),
            ]
        };
        match self {
            Self::UpToDate(c) => {
                let mut lines = versions(c);
                lines.push("FailureMode is up to date.".to_string());
                lines
            }
            Self::UpdateAvailable(c) => {
                let mut lines = versions(c);
                lines.push("An update is available.".to_string());
                if let Some(url) = c.asset_url.as_ref().or(c.release_url.as_ref()) {
                    lines.push(format!("Download: {url}"));
                }
                lines
            }
            Self::NewerThanRelease(c) => {
                let mut lines = versions(c);
                lines.push("This copy is newer than the latest release. Nothing to update.".to_string());
                lines
            }
            Self::OnlyPreReleaseIsNewer(c) => {
                let mut lines = versions(c);
                lines.push(
                    "The newest release is a pre-release, so it is not offered as an update. FailureMode is up to date."
                        .to_string(),
                );
                lines
            }
            Self::CouldNotCheck {
                current_version,
                failure,
            } => vec![
                format!("Current version: v{current_version}"),
                failure.sentence(),
            ],
        }
    }
}

/// The address asked for the latest release: the caller's, else `FAILUREMODE_RELEASES_URL`,
/// else GitHub.
pub fn releases_url(explicit: Option<&str>) -> String {
    explicit
        .map(str::trim)
        .filter(|url| !url.is_empty())
        .map(str::to_string)
        .or_else(|| {
            std::env::var(RELEASES_URL_ENV)
                .ok()
                .map(|url| url.trim().to_string())
                .filter(|url| !url.is_empty())
        })
        .unwrap_or_else(|| DEFAULT_RELEASES_API.to_string())
}

/// Checks whether a newer release exists, for the version this program was built as.
pub async fn check_for_update(api_url_override: Option<&str>) -> UpdateCheck {
    check_for_update_from(
        env!("CARGO_PKG_VERSION"),
        &releases_url(api_url_override),
        Duration::from_secs(10),
    )
    .await
}

fn describe_network_error(err: &reqwest::Error) -> String {
    if err.is_timeout() {
        "it did not answer in time".to_string()
    } else if err.is_connect() {
        "no connection could be made".to_string()
    } else {
        "the request could not be sent".to_string()
    }
}

fn header_number(headers: &reqwest::header::HeaderMap, name: &str) -> Option<u64> {
    headers.get(name)?.to_str().ok()?.trim().parse().ok()
}

/// [`check_for_update`] with the running version, the address and the patience given by the
/// caller, so a test can ask a local stand-in as any version.
pub async fn check_for_update_from(current: &str, url: &str, timeout: Duration) -> UpdateCheck {
    let current = current.trim().trim_start_matches('v').to_string();
    let could_not = |failure: CheckFailure| UpdateCheck::CouldNotCheck {
        current_version: current.clone(),
        failure,
    };

    let client = match reqwest::Client::builder()
        .user_agent(format!("failuremode/{current}"))
        .timeout(timeout)
        .build()
    {
        Ok(client) => client,
        Err(_) => {
            return could_not(CheckFailure::Network {
                reason: "the request could not be sent".to_string(),
            })
        }
    };

    let resp = match client
        .get(url)
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
    {
        Ok(resp) => resp,
        Err(err) => {
            return could_not(CheckFailure::Network {
                reason: describe_network_error(&err),
            })
        }
    };

    let status = resp.status();
    if !status.is_success() {
        let headers = resp.headers().clone();
        let body = resp.text().await.unwrap_or_default().to_ascii_lowercase();
        let out_of_requests = header_number(&headers, "x-ratelimit-remaining") == Some(0);
        let limited = status.as_u16() == 429
            || (status.as_u16() == 403 && (out_of_requests || body.contains("rate limit")));
        if limited {
            let wait_seconds = header_number(&headers, "retry-after").or_else(|| {
                let reset_at = header_number(&headers, "x-ratelimit-reset")?;
                let now = chrono::Utc::now().timestamp().max(0) as u64;
                Some(reset_at.saturating_sub(now))
            });
            return could_not(CheckFailure::RateLimited {
                try_again_in_minutes: wait_seconds.map(|s| s.div_ceil(60).max(1)),
            });
        }
        return could_not(match status.as_u16() {
            404 => CheckFailure::NoReleaseFound,
            401 | 403 => CheckFailure::Private {
                http_status: status.as_u16(),
            },
            other => CheckFailure::ServerError { http_status: other },
        });
    }

    let body: Value = match resp.json().await {
        Ok(body) => body,
        Err(_) => return could_not(CheckFailure::Unreadable),
    };
    let Some(latest) = body["tag_name"]
        .as_str()
        .map(|tag| tag.trim().trim_start_matches('v').to_string())
        .filter(|tag| parse_version(tag).is_some())
    else {
        return could_not(CheckFailure::Unreadable);
    };

    let comparison = ReleaseComparison {
        current_version: current.clone(),
        latest_version: latest.clone(),
        release_url: body["html_url"].as_str().map(str::to_string),
        asset_url: asset_for_this_computer(&body),
    };

    let latest_is_pre_release =
        body["prerelease"].as_bool().unwrap_or(false) || is_pre_release(&latest);
    match compare_versions(&latest, &current) {
        Ordering::Equal => UpdateCheck::UpToDate(comparison),
        Ordering::Less => UpdateCheck::NewerThanRelease(comparison),
        // A pre-release is for people already running pre-releases.
        Ordering::Greater if latest_is_pre_release && !is_pre_release(&current) => {
            UpdateCheck::OnlyPreReleaseIsNewer(comparison)
        }
        Ordering::Greater => UpdateCheck::UpdateAvailable(comparison),
    }
}

/// The download for this computer. The release workflow names it
/// `failuremode-<target>.tar.gz`.
fn asset_for_this_computer(release: &Value) -> Option<String> {
    let assets = release["assets"].as_array()?;
    let wanted = format!("failuremode-{}.tar.gz", current_target_triple());
    let url_of = |asset: &Value| asset["browser_download_url"].as_str().map(str::to_string);
    assets
        .iter()
        .find(|asset| asset["name"].as_str() == Some(wanted.as_str()))
        .and_then(url_of)
        .or_else(|| {
            assets
                .iter()
                .find(|asset| {
                    asset["name"].as_str().is_some_and(|name| {
                        name.contains(current_target_triple()) && name.ends_with(".tar.gz")
                    })
                })
                .and_then(url_of)
        })
}

/// A version split into its numbers and its pre-release part (`rc.1` in `0.1.0-rc.1`).
/// Build metadata after `+` is ignored, as the versioning rules say.
fn parse_version(raw: &str) -> Option<((u64, u64, u64), Option<String>)> {
    let text = raw.trim().trim_start_matches('v');
    let text = text.split('+').next().unwrap_or(text);
    let (numbers, pre) = match text.split_once('-') {
        Some((numbers, pre)) if !pre.is_empty() => (numbers, Some(pre.to_string())),
        Some((numbers, _)) => (numbers, None),
        None => (text, None),
    };
    let mut parts = numbers.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next().map(str::parse::<u64>).transpose().ok()?.unwrap_or(0);
    let patch = parts.next().map(str::parse::<u64>).transpose().ok()?.unwrap_or(0);
    if parts.next().is_some() {
        return None;
    }
    Some(((major, minor, patch), pre))
}

/// True for a version such as `0.1.0-rc.1`.
pub fn is_pre_release(version: &str) -> bool {
    parse_version(version).is_some_and(|(_, pre)| pre.is_some())
}

fn compare_pre_release(a: &str, b: &str) -> Ordering {
    let mut left = a.split('.');
    let mut right = b.split('.');
    loop {
        match (left.next(), right.next()) {
            (None, None) => return Ordering::Equal,
            // A longer pre-release part comes after a shorter one that matches so far.
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(x), Some(y)) => {
                let order = match (x.parse::<u64>(), y.parse::<u64>()) {
                    (Ok(x), Ok(y)) => x.cmp(&y),
                    // Numbers come before words.
                    (Ok(_), Err(_)) => Ordering::Less,
                    (Err(_), Ok(_)) => Ordering::Greater,
                    (Err(_), Err(_)) => x.cmp(y),
                };
                if order != Ordering::Equal {
                    return order;
                }
            }
        }
    }
}

/// Orders two versions the way releases are ordered: by the three numbers, and a
/// pre-release comes before the release it leads up to (`0.1.0-rc.1` < `0.1.0`).
/// A version that cannot be read counts as `0.0.0`.
pub fn compare_versions(a: &str, b: &str) -> Ordering {
    let (a_numbers, a_pre) = parse_version(a).unwrap_or(((0, 0, 0), None));
    let (b_numbers, b_pre) = parse_version(b).unwrap_or(((0, 0, 0), None));
    a_numbers.cmp(&b_numbers).then_with(|| match (a_pre, b_pre) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (Some(a_pre), Some(b_pre)) => compare_pre_release(&a_pre, &b_pre),
    })
}

/// True when `candidate` is a later version than `current`.
pub fn is_newer_semver(current: &str, candidate: &str) -> bool {
    compare_versions(candidate, current) == Ordering::Greater
}

fn current_target_triple() -> &'static str {
    if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        "aarch64-apple-darwin"
    } else if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
        "x86_64-apple-darwin"
    } else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
        "aarch64-unknown-linux-gnu"
    } else {
        "x86_64-unknown-linux-gnu"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_are_ordered_like_releases() {
        assert!(is_newer_semver("0.1.0", "0.2.0"));
        assert!(is_newer_semver("0.1.0", "v0.1.1"));
        assert!(!is_newer_semver("1.0.0", "1.0.0"));
        assert!(!is_newer_semver("1.2.0", "1.1.9"));
        // A pre-release comes before the release it leads up to.
        assert!(is_newer_semver("0.1.0-rc.1", "0.1.0"));
        assert!(!is_newer_semver("0.1.0", "0.1.0-rc.1"));
        assert!(is_newer_semver("0.1.0-rc.1", "0.1.0-rc.2"));
        assert!(is_newer_semver("0.1.0-rc.2", "0.1.0-rc.10"));
        assert!(is_newer_semver("0.1.0", "0.2.0-rc.1"));
        assert!(is_pre_release("v0.1.0-rc.1"));
        assert!(!is_pre_release("0.1.0"));
    }

    #[test]
    fn every_failure_is_one_plain_sentence() {
        let failures = [
            CheckFailure::NoReleaseFound,
            CheckFailure::Private { http_status: 403 },
            CheckFailure::RateLimited {
                try_again_in_minutes: Some(12),
            },
            CheckFailure::RateLimited {
                try_again_in_minutes: None,
            },
            CheckFailure::Network {
                reason: "no connection could be made".to_string(),
            },
            CheckFailure::ServerError { http_status: 502 },
            CheckFailure::Unreadable,
        ];
        for failure in failures {
            let sentence = failure.sentence();
            assert!(sentence.starts_with("FailureMode could not check for updates: "));
            assert!(sentence.ends_with('.'), "{sentence}");
            assert!(!sentence.contains('\n'), "{sentence}");
            assert!(!sentence.to_ascii_lowercase().contains("up to date"), "{sentence}");
        }
    }
}
