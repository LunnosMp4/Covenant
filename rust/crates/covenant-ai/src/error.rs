//! Errors surfaced by the AI crate.
//!
//! Messages are user-facing: they are forwarded to the chat stream `error`
//! event and to the settings panels, so they mirror the TypeScript strings
//! (audit §4.1/§4.3) instead of being generic. API keys never appear here —
//! callers log through `tracing` and only headers are redacted at the transport
//! boundary.

/// Failure of one provider call.
///
/// Clone-friendly and `PartialEq` so tests can assert the exact mapping of HTTP
/// statuses and transport failures.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AiError {
    /// `getOpenAIKey` returned an empty string.
    #[error(
        "OpenAI API key is missing. Add it in Settings > AI > Providers & Keys or set OPENAI_API_KEY."
    )]
    MissingOpenAiKey,
    /// The OpenCode key is stored in `userData/code/auth.enc` and was absent.
    #[error("OpenCode API key is missing. Add it in Settings > AI > Providers & Keys.")]
    MissingOpenCodeKey,
    /// Invalid caller input (empty prompt, malformed endpoint, ...).
    #[error("{0}")]
    InvalidRequest(String),
    /// Non-2xx HTTP response. `detail` is `''` or `: <body>`.
    #[error("{provider} returned {status}{detail}")]
    Http {
        provider: String,
        status: u16,
        detail: String,
    },
    /// The request never reached the provider (DNS, TLS, connection reset).
    #[error("Could not reach the {provider} API: {message}")]
    Network { provider: String, message: String },
    /// Per-request or client timeout elapsed.
    #[error("Request timed out after {timeout_ms} ms")]
    Timeout { timeout_ms: u64 },
    /// A [`tokio_util::sync::CancellationToken`] fired (user pressed stop).
    #[error("Request cancelled")]
    Cancelled,
    /// The gateway answered but the payload could not be used.
    #[error("{0}")]
    Provider(String),
}

impl AiError {
    /// Builds the `Http` variant from a provider label and a status code.
    pub fn http(provider: impl Into<String>, status: u16, detail: impl Into<String>) -> Self {
        AiError::Http {
            provider: provider.into(),
            status,
            detail: detail.into(),
        }
    }

    /// Builds the `Network` variant from a provider label.
    pub fn network(provider: impl Into<String>, message: impl Into<String>) -> Self {
        AiError::Network {
            provider: provider.into(),
            message: message.into(),
        }
    }

    /// Maps a status code to the OpenAI Admin usage codes (audit §5.5).
    pub const fn is_unauthorized(&self) -> bool {
        matches!(
            self,
            AiError::Http {
                status: 401 | 403,
                ..
            }
        )
    }

    /// Whether a retry can plausibly succeed: transport failures, timeouts,
    /// 408/409/429 and 5xx. Missing keys and 4xx client errors are terminal
    /// (the OpenAI SDK behaves the same way).
    pub const fn is_retryable(&self) -> bool {
        match self {
            AiError::Network { .. } | AiError::Timeout { .. } => true,
            AiError::Http { status, .. } => matches!(status, 408 | 409 | 429) || *status >= 500,
            _ => false,
        }
    }
}
