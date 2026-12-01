//! HTTP plumbing shared by every network call in this crate.
//!
//! Two layers live here:
//!
//! * [`build_client`] builds the single `reqwest::Client` the app shares
//!   (User-Agent `Covenant/<version>`, 20 s connect timeout, resolved proxy,
//!   optional accept-invalid-certs for a self-signed SearXNG endpoint). The
//!   actual round trips still go through [`crate::transport::HttpTransport`],
//!   which keeps providers testable offline.
//! * [`SseDecoder`] / [`SseReader`] turn the incremental body of
//!   `text/event-stream` responses into events without buffering the whole
//!   body. They follow the `event:`/`data:` grammar: comments are skipped,
//!   multi-line `data:` fields are joined with `\n`, `\r\n` is accepted and the
//!   OpenAI `[DONE]` sentinel survives as a normal event.
//!
//! Retries are opt-in ([`retry`]) and reserved for transcription and titles
//! (audit §4.3: 2 attempts, 700 ms apart); search, chat and usage clients never
//! retry.

use std::collections::VecDeque;
use std::future::Future;
use std::time::Duration;

use bytes::Bytes;
use futures_util::StreamExt;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::error::AiError;
use crate::transport::{ByteStream, HttpRequest, HttpTransport, ReqwestTransport, TransportError};

/// Connect timeout shared by every client built here.
pub const DEFAULT_CONNECT_TIMEOUT_MS: u64 = 20_000;
/// User-Agent prefix used by the Electron app: `Covenant/<version>`.
pub const USER_AGENT_PREFIX: &str = "Covenant";
/// Crate version used when the app does not pass its own.
pub const DEFAULT_APP_VERSION: &str = env!("CARGO_PKG_VERSION");
/// Attempts for the transcription/title retry loop (`2 attempts`).
pub const RETRY_ATTEMPTS: usize = 2;
/// Delay between the two retry attempts (`700 ms`).
pub const RETRY_DELAY_MS: u64 = 700;
/// Cap applied when reading an error body.
pub const MAX_ERROR_BODY_BYTES: usize = 4_096;

/// `Covenant/<version>`.
pub fn user_agent(version: &str) -> String {
    format!("{USER_AGENT_PREFIX}/{version}")
}

/// Proxy precedence from audit §3.11: explicit config first, then
/// `OPENAI_PROXY_URL`, `HTTPS_PROXY`, `HTTP_PROXY`. Empty values are skipped.
pub fn resolve_proxy_url(config_proxy_url: Option<&str>) -> Option<String> {
    let mut candidates: Vec<String> = Vec::new();
    if let Some(value) = config_proxy_url {
        candidates.push(value.trim().to_string());
    }
    for key in ["OPENAI_PROXY_URL", "HTTPS_PROXY", "HTTP_PROXY"] {
        if let Ok(value) = std::env::var(key) {
            candidates.push(value.trim().to_string());
        }
    }
    candidates.into_iter().find(|value| !value.is_empty())
}

/// Settings for [`build_client`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientConfig {
    pub version: String,
    /// Already-resolved proxy URL (see [`resolve_proxy_url`]).
    pub proxy_url: Option<String>,
    /// Accept self-signed certificates (SearXNG `allowInsecure`).
    pub accept_invalid_certs: bool,
    pub connect_timeout_ms: u64,
}

impl Default for ClientConfig {
    fn default() -> Self {
        Self {
            version: DEFAULT_APP_VERSION.to_string(),
            proxy_url: None,
            accept_invalid_certs: false,
            connect_timeout_ms: DEFAULT_CONNECT_TIMEOUT_MS,
        }
    }
}

impl ClientConfig {
    pub fn new(version: impl Into<String>) -> Self {
        Self {
            version: version.into(),
            ..Self::default()
        }
    }

    pub fn with_proxy(mut self, proxy_url: Option<impl Into<String>>) -> Self {
        self.proxy_url = proxy_url.map(Into::into);
        self
    }

    pub fn with_accept_invalid_certs(mut self, accept: bool) -> Self {
        self.accept_invalid_certs = accept;
        self
    }
}

/// Builds the shared client. No request timeout is set: per-request budgets
/// come from [`HttpRequest::timeout_ms`] (12 s catalog, 15 s usage, 45 s search,
/// unlimited chat).
pub fn build_client(config: &ClientConfig) -> Result<reqwest::Client, AiError> {
    let mut builder = reqwest::Client::builder()
        .user_agent(user_agent(&config.version))
        .connect_timeout(Duration::from_millis(config.connect_timeout_ms));

    if let Some(proxy_url) = config.proxy_url.as_deref().filter(|url| !url.is_empty()) {
        let proxy = reqwest::Proxy::all(proxy_url)
            .map_err(|error| AiError::InvalidRequest(format!("Invalid proxy URL: {error}")))?;
        builder = builder.proxy(proxy);
    }
    if config.accept_invalid_certs {
        builder = builder.danger_accept_invalid_certs(true);
    }

    builder.build().map_err(|error| {
        AiError::InvalidRequest(format!("Could not build the HTTP client: {error}"))
    })
}

/// [`build_client`] wrapped in the production [`ReqwestTransport`].
pub fn build_transport(config: &ClientConfig) -> Result<ReqwestTransport, AiError> {
    Ok(ReqwestTransport::with_client(build_client(config)?))
}

/// App-facing helper: resolves the config proxy and builds a transport.
pub fn transport_for_config(
    config: &covenant_core::config::AppConfig,
    version: &str,
    accept_invalid_certs: bool,
) -> Result<ReqwestTransport, AiError> {
    let client_config = ClientConfig {
        version: version.to_string(),
        proxy_url: resolve_proxy_url(Some(&config.proxy_url)),
        accept_invalid_certs,
        connect_timeout_ms: DEFAULT_CONNECT_TIMEOUT_MS,
    };
    build_transport(&client_config)
}

// ---------------------------------------------------------------------------
// SSE
// ---------------------------------------------------------------------------

/// One server-sent event. `event` is the `event:` field (`None` for the
/// default `message` type) and `data` is the joined `data:` payload.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SseEvent {
    pub event: Option<String>,
    pub data: String,
    pub id: Option<String>,
}

impl SseEvent {
    /// Parses the payload as JSON (`data` is a single JSON object per line for
    /// OpenAI/OpenCode/Anthropic/Gemini).
    pub fn json(&self) -> Option<Value> {
        serde_json::from_str(&self.data).ok()
    }

    /// OpenAI's terminal sentinel.
    pub fn is_done(&self) -> bool {
        self.data.trim() == "[DONE]"
    }
}

/// Incremental `text/event-stream` parser. Feed it arbitrary byte chunks; it
/// returns the events that completed, keeping partial lines across chunks.
#[derive(Debug, Default)]
pub struct SseDecoder {
    line: Vec<u8>,
    event_name: Option<String>,
    data_lines: Vec<String>,
    id: Option<String>,
    pending: VecDeque<SseEvent>,
}

impl SseDecoder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Appends a chunk and returns the events it completed.
    pub fn feed(&mut self, chunk: &[u8]) -> Vec<SseEvent> {
        self.line.extend_from_slice(chunk);

        while let Some(position) = self.line.iter().position(|byte| *byte == b'\n') {
            let mut raw: Vec<u8> = self.line.drain(..=position).collect();
            // Drop the line feed, then a carriage return (CRLF framing).
            raw.pop();
            if raw.last() == Some(&b'\r') {
                raw.pop();
            }
            self.process_line(&raw);
        }

        self.drain()
    }

    /// Flushes a trailing line/event that was not terminated by a blank line
    /// (some gateways close the socket right after the last `data:` frame).
    pub fn finish(&mut self) -> Vec<SseEvent> {
        if !self.line.is_empty() {
            let raw = std::mem::take(&mut self.line);
            self.process_line(&raw);
        }
        self.dispatch();
        self.drain()
    }

    fn process_line(&mut self, line: &[u8]) {
        if line.is_empty() {
            self.dispatch();
            return;
        }
        if line[0] == b':' {
            // Comment / keep-alive: never dispatched.
            return;
        }

        let (field, value) = match line.iter().position(|byte| *byte == b':') {
            Some(position) => {
                let mut value = &line[position + 1..];
                if value.first() == Some(&b' ') {
                    value = &value[1..];
                }
                (&line[..position], value)
            }
            None => (line, &[][..]),
        };

        let field = String::from_utf8_lossy(field);
        let value = String::from_utf8_lossy(value);
        match field.as_ref() {
            "event" => self.event_name = Some(value.into_owned()),
            "data" => self.data_lines.push(value.into_owned()),
            "id" => self.id = Some(value.into_owned()),
            // `retry:` and unknown fields are ignored.
            _ => {}
        }
    }

    fn dispatch(&mut self) {
        let event_name = self.event_name.take();
        let data_lines = std::mem::take(&mut self.data_lines);
        let id = self.id.take();

        if data_lines.is_empty() {
            return;
        }
        let data = data_lines.join("\n");
        if data.is_empty() {
            return;
        }
        self.pending.push_back(SseEvent {
            event: event_name,
            data,
            id,
        });
    }

    fn drain(&mut self) -> Vec<SseEvent> {
        self.pending.drain(..).collect()
    }
}

/// Pulls SSE events out of an incremental response body.
pub struct SseReader {
    stream: ByteStream,
    decoder: SseDecoder,
    pending: VecDeque<SseEvent>,
    finished: bool,
}

impl SseReader {
    pub fn new(stream: ByteStream) -> Self {
        Self {
            stream,
            decoder: SseDecoder::new(),
            pending: VecDeque::new(),
            finished: false,
        }
    }

    /// Next event, `None` at end of body, `Some(Err(_))` on a transport
    /// failure. Error items are terminal.
    pub async fn next(&mut self) -> Option<Result<SseEvent, TransportError>> {
        loop {
            if let Some(event) = self.pending.pop_front() {
                return Some(Ok(event));
            }
            if self.finished {
                return None;
            }
            match self.stream.next().await {
                Some(Ok(chunk)) => {
                    self.pending.extend(self.decoder.feed(&chunk));
                }
                Some(Err(error)) => {
                    self.finished = true;
                    return Some(Err(error));
                }
                None => {
                    self.finished = true;
                    self.pending.extend(self.decoder.finish());
                }
            }
        }
    }
}

/// Reads an error body (capped at [`MAX_ERROR_BODY_BYTES`]) so providers can
/// surface the gateway message instead of a bare status code.
pub async fn read_stream_body(mut body: ByteStream, limit: usize) -> String {
    let mut collected: Vec<u8> = Vec::new();
    while let Some(chunk) = body.next().await {
        let Ok(chunk) = chunk else {
            break;
        };
        let remaining = limit.saturating_sub(collected.len());
        if remaining == 0 {
            break;
        }
        let take = remaining.min(chunk.len());
        collected.extend_from_slice(&chunk[..take]);
        if take < chunk.len() {
            break;
        }
    }
    String::from_utf8_lossy(&collected).trim().to_string()
}

/// Extracts a gateway error message from a JSON or text error body.
pub fn extract_error_message(body: &str) -> Option<String> {
    let value: Value = serde_json::from_str(body).ok()?;
    value
        .get("error")
        .and_then(|error| error.get("message"))
        .or_else(|| value.get("message"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|message| !message.is_empty())
        .map(str::to_owned)
}

// ---------------------------------------------------------------------------
// Cancellation / retry
// ---------------------------------------------------------------------------

/// Races a future against a cancellation token. Dropping the future aborts the
/// in-flight request (reqwest closes the socket).
pub async fn with_cancellation<T, F>(
    cancel: Option<&CancellationToken>,
    future: F,
) -> Result<T, AiError>
where
    F: Future<Output = Result<T, AiError>>,
{
    match cancel {
        Some(token) => {
            tokio::select! {
                biased;
                _ = token.cancelled() => Err(AiError::Cancelled),
                result = future => result,
            }
        }
        None => future.await,
    }
}

/// Sends a request through the transport, cancelling it when the token fires.
pub async fn send_cancellable(
    transport: &dyn HttpTransport,
    request: HttpRequest,
    provider: &str,
    cancel: Option<&CancellationToken>,
) -> Result<crate::transport::HttpResponse, AiError> {
    with_cancellation(cancel, async {
        transport
            .send(request)
            .await
            .map_err(|error| error.into_ai(provider))
    })
    .await
}

/// Builds the usage-client error from a [`TransportError`].
impl TransportError {
    /// Maps transport failures onto [`AiError`].
    pub fn into_ai(self, provider: &str) -> AiError {
        match self {
            TransportError::Timeout(timeout_ms) => AiError::Timeout { timeout_ms },
            TransportError::Request(message) => AiError::network(provider, message),
            TransportError::Invalid(message) => {
                AiError::InvalidRequest(format!("Invalid HTTP request: {message}"))
            }
        }
    }
}

/// Runs `operation` up to `attempts` times with `delay` between failures.
/// Used by transcription and title generation only (chat never retries).
pub async fn retry<F, Fut, T>(
    attempts: usize,
    delay: Duration,
    mut operation: F,
) -> Result<T, AiError>
where
    F: FnMut(usize) -> Fut,
    Fut: Future<Output = Result<T, AiError>>,
{
    let attempts = attempts.max(1);
    let mut last_error: Option<AiError> = None;

    for attempt in 0..attempts {
        if attempt > 0 && !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }
        match operation(attempt).await {
            Ok(value) => return Ok(value),
            Err(error) => {
                tracing::warn!(
                    attempt = attempt + 1,
                    attempts,
                    error = %error,
                    "provider call failed"
                );
                if !error.is_retryable() {
                    return Err(error);
                }
                last_error = Some(error);
            }
        }
    }

    Err(last_error.unwrap_or_else(|| {
        AiError::Provider("The operation failed without a reported error.".to_string())
    }))
}

/// [`retry`] with the transcription/title defaults (2 attempts, 700 ms).
pub async fn retry_once<F, Fut, T>(operation: F) -> Result<T, AiError>
where
    F: FnMut(usize) -> Fut,
    Fut: Future<Output = Result<T, AiError>>,
{
    retry(
        RETRY_ATTEMPTS,
        Duration::from_millis(RETRY_DELAY_MS),
        operation,
    )
    .await
}

/// Convenience wrapper for bodies that are already buffered.
pub fn bytes_stream_from(body: impl Into<Vec<u8>>) -> ByteStream {
    let bytes = Bytes::from(body.into());
    Box::pin(futures_util::stream::iter(vec![Ok(bytes)]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn user_agent_matches_the_electron_format() {
        assert_eq!(user_agent("1.14.2"), "Covenant/1.14.2");
    }

    #[test]
    fn proxy_precedence_prefers_the_explicit_config() {
        // The environment is process-wide, so only assert the config wins.
        assert_eq!(
            resolve_proxy_url(Some(" http://config:8080 ")).as_deref(),
            Some("http://config:8080")
        );
        assert_eq!(resolve_proxy_url(Some("   ")), resolve_proxy_url(None));
    }

    #[test]
    fn sse_decoder_parses_a_single_event() {
        let mut decoder = SseDecoder::new();
        let events = decoder.feed(b"event: content\ndata: {\"a\":1}\n\n");
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].event.as_deref(), Some("content"));
        assert_eq!(events[0].data, "{\"a\":1}");
        assert_eq!(events[0].json(), Some(json!({ "a": 1 })));
    }

    #[test]
    fn sse_decoder_joins_multi_line_data() {
        let mut decoder = SseDecoder::new();
        let events = decoder.feed(b"data: first\ndata: second\n\n");
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].event, None);
        assert_eq!(events[0].data, "first\nsecond");
    }

    #[test]
    fn sse_decoder_skips_comments_and_blank_events() {
        let mut decoder = SseDecoder::new();
        let events = decoder.feed(b": keep-alive\n\ndata\n\n");
        assert!(events.is_empty(), "comments and empty data are not events");

        let events = decoder.feed(b"\n\ndata: real\n\n");
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].data, "real");
    }

    #[test]
    fn sse_decoder_handles_partial_chunks_across_line_boundaries() {
        let mut decoder = SseDecoder::new();
        assert!(decoder.feed(b"event: resp").is_empty());
        assert!(decoder.feed(b"onse.completed\ndata: {\"type\"").is_empty());
        let events = decoder.feed(b":\"response.completed\"}\n\n");
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].event.as_deref(), Some("response.completed"));
        assert_eq!(events[0].data, "{\"type\":\"response.completed\"}");
    }

    #[test]
    fn sse_decoder_handles_crlf_and_a_final_unterminated_event() {
        let mut decoder = SseDecoder::new();
        let events = decoder.feed(b"data: one\r\n\r\ndata: two");
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].data, "one");

        let events = decoder.finish();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].data, "two");
        assert!(decoder.finish().is_empty());
    }

    #[test]
    fn sse_decoder_dispatches_the_done_sentinel() {
        let mut decoder = SseDecoder::new();
        let events = decoder.feed(b"data: [DONE]\n\n");
        assert_eq!(events.len(), 1);
        assert!(events[0].is_done());
    }

    #[tokio::test]
    async fn sse_reader_streams_events_without_buffering() {
        use crate::transport::HttpResponseStream;

        let chunks = vec![
            b"data: {\"n\":1}".to_vec(),
            b"\n\ndata: {\"n\":2}".to_vec(),
            b"\n\n".to_vec(),
        ];
        let response = HttpResponseStream::from_chunks(200, Vec::new(), chunks);
        let mut reader = SseReader::new(response.body);
        let mut values = Vec::new();
        while let Some(event) = reader.next().await {
            let event = event.expect("event");
            values.push(event.json().expect("json")["n"].clone());
        }
        assert_eq!(values, vec![json!(1), json!(2)]);
    }

    #[tokio::test]
    async fn read_stream_body_respects_the_cap() {
        let body: ByteStream = Box::pin(futures_util::stream::iter(vec![
            Ok(Bytes::from_static(b"abcdefgh")),
            Ok(Bytes::from_static(b"ijklmnop")),
        ]));
        assert_eq!(read_stream_body(body, 10).await, "abcdefghij");
    }

    #[test]
    fn error_messages_are_extracted_from_gateway_bodies() {
        assert_eq!(
            extract_error_message("{\"error\":{\"message\":\"bad key\"}}").as_deref(),
            Some("bad key")
        );
        assert_eq!(
            extract_error_message("{\"message\":\"rate limited\"}").as_deref(),
            Some("rate limited")
        );
        assert_eq!(extract_error_message("not json"), None);
    }

    #[tokio::test]
    async fn retry_stops_on_the_first_success() {
        let mut attempts = 0;
        let result: Result<u8, AiError> = retry(3, Duration::ZERO, |_| {
            attempts += 1;
            let current = attempts;
            async move {
                if current < 3 {
                    Err(AiError::Timeout { timeout_ms: 1 })
                } else {
                    Ok(7)
                }
            }
        })
        .await;

        assert_eq!(result, Ok(7));
        assert_eq!(attempts, 3);
    }

    #[tokio::test]
    async fn retry_stops_on_terminal_errors() {
        let mut attempts = 0;
        let result: Result<(), AiError> = retry(3, Duration::ZERO, |_| {
            attempts += 1;
            async { Err(AiError::MissingOpenAiKey) }
        })
        .await;
        assert_eq!(result, Err(AiError::MissingOpenAiKey));
        assert_eq!(attempts, 1);
    }

    #[test]
    fn retryable_errors_match_the_sdk_rules() {
        assert!(AiError::Timeout { timeout_ms: 1 }.is_retryable());
        assert!(AiError::network("OpenAI", "reset").is_retryable());
        assert!(AiError::http("OpenAI", 429, "").is_retryable());
        assert!(AiError::http("OpenAI", 503, "").is_retryable());
        assert!(!AiError::http("OpenAI", 401, "").is_retryable());
        assert!(!AiError::InvalidRequest("x".into()).is_retryable());
        assert!(!AiError::Provider("x".into()).is_retryable());
    }

    #[tokio::test]
    async fn retry_reports_the_last_error() {
        let result: Result<(), AiError> =
            retry_once(|_| async { Err(AiError::Provider("still down".to_string())) }).await;
        assert_eq!(result, Err(AiError::Provider("still down".to_string())));
    }

    #[tokio::test]
    async fn cancellation_wins_over_a_pending_future() {
        let token = CancellationToken::new();
        token.cancel();
        let result: Result<(), AiError> = with_cancellation(Some(&token), async {
            tokio::time::sleep(Duration::from_secs(60)).await;
            Ok(())
        })
        .await;
        assert_eq!(result, Err(AiError::Cancelled));
    }

    #[test]
    fn transport_errors_map_to_ai_errors() {
        assert_eq!(
            TransportError::Timeout(1_500).into_ai("OpenAI"),
            AiError::Timeout { timeout_ms: 1_500 }
        );
        assert_eq!(
            TransportError::Request("dns".into()).into_ai("OpenAI"),
            AiError::Network {
                provider: "OpenAI".into(),
                message: "dns".into()
            }
        );
        assert!(matches!(
            TransportError::Invalid("header".into()).into_ai("OpenAI"),
            AiError::InvalidRequest(_)
        ));
    }
}
