//! Network providers for Covenant: chat streaming (OpenAI Responses, OpenCode
//! gateway), titles, web search and usage/billing clients.
//!
//! Everything network-bound goes through [`transport::HttpTransport`], so the
//! whole crate is testable offline with [`transport::MockTransport`]; the
//! production implementation is [`transport::ReqwestTransport`], built by the
//! app with [`http::build_client`] (proxy, User-Agent, TLS policy).
//!
//! Layers:
//!
//! * [`provider`] — [`provider::ChatProvider`] trait, request/event plumbing,
//!   tool execution and the delta coalescer.
//! * [`openai`] — Responses API payloads + SSE parser + tool loop.
//! * [`opencode`] — OpenCode gateway: responses / chat-completions / messages /
//!   generate-content routes.
//! * [`title`] — conversation title generation and the local fallback.
//! * [`search`] — SearXNG / Tavily / Exa / OpenAI / native adapters, auto
//!   resolution, fallback and timeouts.
//! * [`usage`] — OpenAI Admin and OpenCode Console clients with independent
//!   route degradation.
//! * [`http`] — shared `reqwest` client, SSE decoder, retry and cancellation.
//!
//! Invariants: no `unwrap`/`expect`/`panic`/`unsafe` outside tests, no API key
//! in any log line, streaming never buffers the whole response body, and
//! cancellation is a [`tokio_util::sync::CancellationToken`].

pub mod error;
pub mod http;
pub mod openai;
pub mod opencode;
pub mod provider;
pub mod search;
pub mod title;
pub mod transport;
pub mod usage;

pub use error::AiError;
pub use openai::{OpenAiProvider, ResponsesClient};
pub use opencode::OpenCodeProvider;
pub use provider::{
    ChatProvider, ChatRequest, ChatSink, ResolvedModel, StreamSummary, ToolCall, ToolDefinition,
    ToolInvoker, ToolKind, ToolOutcome, WebSearchMode,
};
pub use search::{
    SearchOptions, SearchOutcome, SearchResult, SearchSecrets, SearchTimeout, WebSearchProvider,
    WebSearchService,
};
pub use title::{fallback_title, normalize_generated_title};
pub use usage::{
    AdminUsageError, ConsoleUsageError, OpenAiAdminClient, OpenCodeUsageClient,
    OpenCodeUsagePayloads, UsageProject, UsageQuery,
};

/// Builds the active chat provider (`resolveChatProvider`).
///
/// The OpenAI key is read from the config (then `OPENAI_API_KEY`); the OpenCode
/// key is passed explicitly because it is decrypted from
/// `userData/code/auth.enc` by the app.
pub fn chat_provider_from_config(
    config: &covenant_core::config::AppConfig,
    transport: std::sync::Arc<dyn transport::HttpTransport>,
    opencode_api_key: Option<&str>,
    version: &str,
) -> Result<std::sync::Arc<dyn ChatProvider>, AiError> {
    match config.chat_provider {
        covenant_core::models::ChatProviderId::Openai => Ok(std::sync::Arc::new(
            OpenAiProvider::from_config(config, transport, version)?,
        )),
        covenant_core::models::ChatProviderId::Opencode => {
            let api_key = opencode_api_key
                .map(str::trim)
                .filter(|key| !key.is_empty())
                .ok_or(AiError::MissingOpenCodeKey)?;
            let model = covenant_core::models::active_chat_model(
                covenant_core::models::ChatProviderId::Opencode,
                &config.chat_model,
                &config.opencode_chat_model,
            );
            let provider =
                OpenCodeProvider::new(transport, api_key, config.opencode_plan, model, None)?
                    .with_version(version);
            Ok(std::sync::Arc::new(provider))
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::transport::MockTransport;
    use covenant_core::models::ChatProviderId;

    #[test]
    fn factory_requires_the_active_provider_key() {
        let transport: Arc<dyn transport::HttpTransport> = Arc::new(MockTransport::new());

        let openai = covenant_core::config::AppConfig::default();
        assert_eq!(
            chat_provider_from_config(&openai, transport.clone(), None, "1.0.0").err(),
            Some(AiError::MissingOpenAiKey)
        );

        let opencode = covenant_core::config::AppConfig {
            chat_provider: ChatProviderId::Opencode,
            ..Default::default()
        };
        assert_eq!(
            chat_provider_from_config(&opencode, transport, None, "1.0.0").err(),
            Some(AiError::MissingOpenCodeKey)
        );
    }

    #[test]
    fn factory_builds_the_configured_provider() {
        let transport: Arc<dyn transport::HttpTransport> = Arc::new(MockTransport::new());

        let openai = covenant_core::config::AppConfig {
            api_key: "sk-test".to_string(),
            ..Default::default()
        };
        let provider =
            chat_provider_from_config(&openai, transport.clone(), None, "1.0.0").expect("OpenAI");
        assert_eq!(provider.provider_id(), ChatProviderId::Openai);
        assert_eq!(provider.model(), "gpt-6-luna");

        let opencode = covenant_core::config::AppConfig {
            api_key: "sk-test".to_string(),
            chat_provider: ChatProviderId::Opencode,
            opencode_chat_model: "glm-5.3".to_string(),
            ..Default::default()
        };
        let provider = chat_provider_from_config(&opencode, transport, Some("oc-key"), "1.0.0")
            .expect("OpenCode");
        assert_eq!(provider.provider_id(), ChatProviderId::Opencode);
        assert_eq!(provider.model(), "glm-5.3");
    }
}
