use thiserror::Error;

/// Errors produced by Tier-2 critic evaluation, provider communication, or policy enforcement.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum CriticError {
    /// Network or HTTP transport failure when calling an LLM endpoint.
    #[error("HTTP transport error: {0}")]
    Http(String),

    /// Upstream provider returned a non-success status or API-level error.
    #[error("critic provider error: {0}")]
    Provider(String),

    /// Failed to parse or validate the critic's structured JSON verdict.
    #[error("failed to parse critic verdict: {0}")]
    Parse(String),

    /// Evaluation blocked because data classification forbids sending the run to a non-VPC provider.
    #[error("critic evaluation blocked by data classification policy: {0}")]
    PolicyBlocked(String),

    /// Invalid or incomplete provider configuration (e.g., empty model, base URL, or API key).
    #[error("invalid critic configuration: {0}")]
    Config(String),

    /// The provider did not accept the API key (HTTP 401 or 403).
    #[error("critic provider refused the API key: {0}")]
    Auth(String),

    /// The provider refused the request itself: its shape, its size or the model name
    /// (HTTP 400, 404, 413 or 422). Sending it again will not help.
    #[error("critic provider rejected the request: {0}")]
    Rejected(String),

    /// The provider was rate limited or overloaded and still was after the retries
    /// (HTTP 429, 529 or 5xx).
    #[error("critic provider is busy: {0}")]
    Busy(String),

    /// The model declined to review the run.
    #[error("critic model declined to answer: {0}")]
    Refused(String),
}

impl CriticError {
    /// What a person can do about this error, in plain words.
    pub fn next_step(&self) -> &'static str {
        match self {
            Self::Http(_) => {
                "Check that this computer can reach the critic provider (--critic-url), then restart FailureMode if the address was wrong."
            }
            Self::Auth(_) => {
                "Check the critic API key (--critic-api-key or FAILUREMODE_CRITIC_API_KEY) and that it is allowed to use the model, then restart FailureMode."
            }
            Self::Rejected(_) => {
                "Check that --critic-model names a model your account can use and that --critic matches the kind of endpoint in --critic-url. For Anthropic models use --critic anthropic. Then restart FailureMode."
            }
            Self::Busy(_) => {
                "The critic provider is rate limited or overloaded. Runs are marked Needs review until it answers again. If this lasts, send fewer runs or raise the account's limits."
            }
            Self::Provider(_) => {
                "The critic provider returned an error. If it keeps happening, check the provider's status page and the detail below."
            }
            Self::Parse(_) | Self::Refused(_) => {
                "The model's answer could not be used for this run. If it keeps happening, try another --critic-model."
            }
            Self::PolicyBlocked(_) => {
                "This run's data classification does not allow sending it to the configured critic. Configure a critic inside your network with --critic-vpc-local, or accept that these runs get the built-in check only."
            }
            Self::Config(_) => {
                "Check the critic settings (--critic, --critic-model, --critic-url, --critic-api-key), then restart FailureMode."
            }
        }
    }
}
