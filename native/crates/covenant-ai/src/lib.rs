//! Covenant AI pipeline: provider resolution, request building, SSE streaming,
//! the tool loop, web-search adapters, the OpenCode model catalog, usage
//! parsing and the small LLM helpers (conversation titles, task evaluation).
//!
//! Everything network-facing goes through [`transport::HttpTransport`], so the
//! crate is fully testable offline with [`transport::MockTransport`]. Business
//! types and pure normalizers live in `covenant-core`; this crate only owns the
//! wire formats and the orchestration around them.

#![forbid(unsafe_code)]

pub mod catalog;
pub mod completion;
pub mod error;
pub mod params;
pub mod provider;
pub mod search;
pub mod sse;
pub mod stream;
pub mod tasks;
pub mod title;
pub mod transport;
pub mod usage;

pub use error::{AiError, AiResult};
pub use params::{
    build_request_body, build_response_params, build_responses_body, build_responses_input,
    sanitize_messages, RequestFamily, ResponseParams, SanitizedMessage, ToolDefinition,
};
pub use provider::{resolve_chat_provider, ProviderContext, ProviderKeys};
pub use stream::{start_chat_stream, ChatStream, ToolInvocation, ToolInvoker};
pub use transport::{
    HttpRequest, HttpResponse, HttpTransport, MockResponse, MockTransport, ReqwestTransport,
};
