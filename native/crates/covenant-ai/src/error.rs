//! Typed errors for the AI pipeline.
//!
//! Messages are user-visible where the TypeScript app shows them (missing key,
//! empty prompt), so they are kept verbatim. Secrets are never included in an
//! error: transport errors only carry the underlying library message.

use crate::transport::TransportError;

/// Failure of a provider, streaming, search or usage operation.
#[derive(Debug, thiserror::Error)]
pub enum AiError {
    /// `Prompt cannot be empty.` (chat + title generation).
    #[error("Prompt cannot be empty.")]
    EmptyPrompt,
    /// A provider/API message already formatted for the user.
    #[error("{0}")]
    Message(String),
    /// The transport itself failed (DNS, TLS, socket, ...).
    #[error(transparent)]
    Transport(#[from] TransportError),
    /// The provider returned a non-success status.
    #[error("the model returned HTTP {status}: {message}")]
    Http { status: u16, message: String },
    /// The response body did not match the expected shape.
    #[error("invalid response: {0}")]
    InvalidResponse(String),
    /// JSON parsing failed.
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

impl AiError {
    /// Shorthand for [`AiError::Message`].
    pub fn message(message: impl Into<String>) -> Self {
        AiError::Message(message.into())
    }

    /// True when the caller aborted the request rather than the provider
    /// failing; callers translate this into `done { stopped: true }`.
    pub fn is_abort(&self) -> bool {
        false
    }
}

/// Convenience alias.
pub type AiResult<T> = Result<T, AiError>;
