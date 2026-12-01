//! HTTP plumbing shared by every network call in this crate.
//!
//! All requests go through [`HttpTransport`] so the streaming pipeline,
//! catalog, usage clients and search adapters can be exercised offline with
//! [`MockTransport`]. The production implementation is [`ReqwestTransport`]
//! (rustls, no OpenSSL); the app crate owns proxy/TLS policy by building the
//! `reqwest::Client` itself and passing it in with [`ReqwestTransport::with_client`].

use std::collections::VecDeque;
use std::pin::Pin;
use std::sync::Mutex;
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use futures_util::{stream, Stream};
use serde_json::Value;

/// Default User-Agent used by the Electron app (`Covenant/<version>`).
pub const DEFAULT_USER_AGENT: &str = "Covenant/0.0.0";

/// HTTP verbs this crate needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HttpMethod {
    Get,
    Post,
}

impl HttpMethod {
    pub const fn as_str(self) -> &'static str {
        match self {
            HttpMethod::Get => "GET",
            HttpMethod::Post => "POST",
        }
    }
}

/// A transport-agnostic request. Headers are a list (not a map) so duplicates
/// and insertion order survive, and so tests can assert on them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpRequest {
    pub method: HttpMethod,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
    /// Per-request timeout; `None` uses the transport's default.
    pub timeout_ms: Option<u64>,
}

impl HttpRequest {
    pub fn get(url: impl Into<String>) -> Self {
        Self {
            method: HttpMethod::Get,
            url: url.into(),
            headers: Vec::new(),
            body: None,
            timeout_ms: None,
        }
    }

    pub fn post(url: impl Into<String>) -> Self {
        Self {
            method: HttpMethod::Post,
            url: url.into(),
            headers: Vec::new(),
            body: None,
            timeout_ms: None,
        }
    }

    /// JSON POST: sets the JSON content type and accepts JSON back.
    pub fn post_json(url: impl Into<String>, body: &Value) -> Self {
        let bytes = match serde_json::to_vec(body) {
            Ok(bytes) => bytes,
            // Serializing a `Value` cannot fail; keep a valid fallback anyway.
            Err(_) => Vec::from("null".as_bytes()),
        };
        Self {
            method: HttpMethod::Post,
            url: url.into(),
            headers: vec![
                ("Content-Type".into(), "application/json".into()),
                ("Accept".into(), "application/json".into()),
            ],
            body: Some(bytes),
            timeout_ms: None,
        }
    }

    pub fn with_header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }

    pub fn with_headers<I, K, V>(mut self, headers: I) -> Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: Into<String>,
        V: Into<String>,
    {
        for (name, value) in headers {
            self.headers.push((name.into(), value.into()));
        }
        self
    }

    pub fn with_timeout_ms(mut self, timeout_ms: Option<u64>) -> Self {
        self.timeout_ms = timeout_ms;
        self
    }

    /// Case-insensitive header lookup.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    pub fn json_body(&self) -> Option<Value> {
        let body = self.body.as_deref()?;
        serde_json::from_slice(body).ok()
    }
}

/// A fully buffered response. Streaming responses use [`HttpResponseStream`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl HttpResponse {
    pub fn new(status: u16, body: impl Into<Vec<u8>>) -> Self {
        Self {
            status,
            headers: Vec::new(),
            body: body.into(),
        }
    }

    pub fn json(status: u16, value: &Value) -> Self {
        let body = serde_json::to_vec(value).unwrap_or_default();
        Self {
            status,
            headers: vec![("Content-Type".into(), "application/json".into())],
            body,
        }
    }

    pub fn is_success(&self) -> bool {
        (200..300).contains(&self.status)
    }

    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    pub fn json_value(&self) -> Option<Value> {
        serde_json::from_slice(&self.body).ok()
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

/// Byte stream carrying an HTTP response body (SSE, JSON, ...).
pub type ByteStream = Pin<Box<dyn Stream<Item = Result<Bytes, TransportError>> + Send>>;

/// A response whose body is consumed incrementally.
pub struct HttpResponseStream {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: ByteStream,
}

impl HttpResponseStream {
    /// Wraps a buffered response as a one-chunk stream. Used by the default
    /// [`HttpTransport::send_stream`] and by tests that do not need chunking.
    pub fn single(response: HttpResponse) -> Self {
        let status = response.status;
        let headers = response.headers;
        let body: ByteStream = Box::pin(stream::iter(vec![Ok::<Bytes, TransportError>(
            Bytes::from(response.body),
        )]));
        Self {
            status,
            headers,
            body,
        }
    }

    pub fn from_chunks(status: u16, headers: Vec<(String, String)>, chunks: Vec<Vec<u8>>) -> Self {
        let body: ByteStream = Box::pin(stream::iter(chunks.into_iter().map(|chunk| {
            Ok::<Bytes, TransportError>(Bytes::from(chunk))
        })));
        Self {
            status,
            headers,
            body,
        }
    }

    pub fn is_success(&self) -> bool {
        (200..300).contains(&self.status)
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

/// Failure of a single HTTP round trip. Status codes are *not* errors: they are
/// part of [`HttpResponse`] so each caller can map them to its own message.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TransportError {
    #[error("HTTP request failed: {0}")]
    Request(String),
    #[error("HTTP request timed out after {0} ms")]
    Timeout(u64),
    #[error("invalid HTTP request: {0}")]
    Invalid(String),
}

impl TransportError {
    pub fn is_timeout(&self) -> bool {
        matches!(self, TransportError::Timeout(_))
    }
}

/// Every outbound request in this crate goes through this trait.
#[async_trait]
pub trait HttpTransport: Send + Sync {
    async fn send(&self, request: HttpRequest) -> Result<HttpResponse, TransportError>;

    /// Streaming variant. The default buffers through [`Self::send`]; production
    /// transports override it to expose the socket body.
    async fn send_stream(
        &self,
        request: HttpRequest,
    ) -> Result<HttpResponseStream, TransportError> {
        let response = self.send(request).await?;
        Ok(HttpResponseStream::single(response))
    }
}

/// Production transport backed by `reqwest` + rustls.
pub struct ReqwestTransport {
    client: reqwest::Client,
}

impl ReqwestTransport {
    /// Builds a client with a 20 s connect timeout. No request timeout is set
    /// on the client: per-request timeouts come from [`HttpRequest::timeout_ms`]
    /// (the audit's 12 s / 15 s / 45 s budgets).
    pub fn new() -> Result<Self, TransportError> {
        let client = reqwest::Client::builder()
            .user_agent(DEFAULT_USER_AGENT)
            .connect_timeout(Duration::from_secs(20))
            .build()
            .map_err(|error| TransportError::Request(error.to_string()))?;
        Ok(Self { client })
    }

    /// Uses an externally configured client (proxy, TLS, extra root certs).
    pub fn with_client(client: reqwest::Client) -> Self {
        Self { client }
    }

    pub fn client(&self) -> &reqwest::Client {
        &self.client
    }

    fn build(&self, request: &HttpRequest) -> Result<reqwest::RequestBuilder, TransportError> {
        let method = match request.method {
            HttpMethod::Get => reqwest::Method::GET,
            HttpMethod::Post => reqwest::Method::POST,
        };
        let mut builder = self.client.request(method, &request.url);
        for (name, value) in &request.headers {
            let header_name = reqwest::header::HeaderName::from_bytes(name.as_bytes())
                .map_err(|error| TransportError::Invalid(error.to_string()))?;
            let header_value = reqwest::header::HeaderValue::from_str(value)
                .map_err(|error| TransportError::Invalid(error.to_string()))?;
            builder = builder.header(header_name, header_value);
        }
        if let Some(timeout_ms) = request.timeout_ms {
            builder = builder.timeout(Duration::from_millis(timeout_ms));
        }
        if let Some(body) = &request.body {
            builder = builder.body(body.clone());
        }
        Ok(builder)
    }

    fn map_error(error: reqwest::Error, timeout_ms: Option<u64>) -> TransportError {
        if error.is_timeout() {
            TransportError::Timeout(timeout_ms.unwrap_or(0))
        } else {
            TransportError::Request(error.to_string())
        }
    }
}

#[async_trait]
impl HttpTransport for ReqwestTransport {
    async fn send(&self, request: HttpRequest) -> Result<HttpResponse, TransportError> {
        let timeout_ms = request.timeout_ms;
        let response = self
            .build(&request)?
            .send()
            .await
            .map_err(|error| Self::map_error(error, timeout_ms))?;
        let status = response.status().as_u16();
        let headers = response
            .headers()
            .iter()
            .map(|(name, value)| {
                (
                    name.as_str().to_string(),
                    String::from_utf8_lossy(value.as_bytes()).into_owned(),
                )
            })
            .collect();
        let body = response
            .bytes()
            .await
            .map_err(|error| Self::map_error(error, timeout_ms))?
            .to_vec();
        Ok(HttpResponse {
            status,
            headers,
            body,
        })
    }

    async fn send_stream(
        &self,
        request: HttpRequest,
    ) -> Result<HttpResponseStream, TransportError> {
        let timeout_ms = request.timeout_ms;
        let response = self
            .build(&request)?
            .send()
            .await
            .map_err(|error| Self::map_error(error, timeout_ms))?;
        let status = response.status().as_u16();
        let headers = response
            .headers()
            .iter()
            .map(|(name, value)| {
                (
                    name.as_str().to_string(),
                    String::from_utf8_lossy(value.as_bytes()).into_owned(),
                )
            })
            .collect();
        let body: ByteStream = Box::pin(
            response
                .bytes_stream()
                .map(move |item| item.map_err(|error| Self::map_error(error, timeout_ms))),
        );
        Ok(HttpResponseStream {
            status,
            headers,
            body,
        })
    }
}

// `StreamExt::map` is needed by the streaming override above.
use futures_util::StreamExt as _;

/// One queued response for [`MockTransport`].
#[derive(Debug, Clone)]
pub struct MockResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    /// Body chunks. More than one chunk simulates a split SSE stream.
    pub chunks: Vec<Vec<u8>>,
    /// Artificial latency, used to exercise timeout paths.
    pub delay_ms: u64,
}

impl MockResponse {
    pub fn new(status: u16, body: impl Into<Vec<u8>>) -> Self {
        Self {
            status,
            headers: Vec::new(),
            chunks: vec![body.into()],
            delay_ms: 0,
        }
    }

    pub fn json(value: &Value) -> Self {
        let body = serde_json::to_vec(value).unwrap_or_default();
        Self {
            status: 200,
            headers: vec![("Content-Type".into(), "application/json".into())],
            chunks: vec![body],
            delay_ms: 0,
        }
    }

    pub fn status(status: u16) -> Self {
        Self::new(status, Vec::new())
    }

    pub fn chunks(status: u16, chunks: Vec<Vec<u8>>) -> Self {
        Self {
            status,
            headers: vec![("Content-Type".into(), "text/event-stream".into())],
            chunks,
            delay_ms: 0,
        }
    }

    pub fn with_header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }

    pub fn with_delay_ms(mut self, delay_ms: u64) -> Self {
        self.delay_ms = delay_ms;
        self
    }

    fn into_buffered(self) -> HttpResponse {
        HttpResponse {
            status: self.status,
            headers: self.headers,
            body: self.chunks.concat(),
        }
    }
}

struct MatchedResponses {
    needle: String,
    responses: VecDeque<MockResponse>,
}

/// Offline transport: a FIFO response queue plus URL-matcher rules, recording
/// every request it sees.
#[derive(Default)]
pub struct MockTransport {
    queue: Mutex<VecDeque<MockResponse>>,
    matchers: Mutex<Vec<MatchedResponses>>,
    requests: Mutex<Vec<HttpRequest>>,
}

impl MockTransport {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn enqueue(&self, response: MockResponse) -> &Self {
        lock(&self.queue).push_back(response);
        self
    }

    pub fn enqueue_json(&self, value: &Value) -> &Self {
        self.enqueue(MockResponse::json(value))
    }

    pub fn enqueue_text(&self, status: u16, body: impl Into<String>) -> &Self {
        self.enqueue(MockResponse::new(status, body.into().into_bytes()))
    }

    /// Queues a response that is returned whenever the request URL contains
    /// `needle`, before falling back to the FIFO queue.
    pub fn enqueue_for(&self, needle: impl Into<String>, response: MockResponse) -> &Self {
        let needle = needle.into();
        let mut matchers = lock(&self.matchers);
        if let Some(existing) = matchers.iter_mut().find(|entry| entry.needle == needle) {
            existing.responses.push_back(response);
        } else {
            let mut responses = VecDeque::new();
            responses.push_back(response);
            matchers.push(MatchedResponses { needle, responses });
        }
        self
    }

    fn take_response(&self, url: &str) -> Option<MockResponse> {
        {
            let mut matchers = lock(&self.matchers);
            if let Some(existing) = matchers
                .iter_mut()
                .find(|entry| url.contains(&entry.needle))
            {
                if let Some(response) = existing.responses.pop_front() {
                    return Some(response);
                }
            }
        }
        lock(&self.queue).pop_front()
    }

    pub fn requests(&self) -> Vec<HttpRequest> {
        lock(&self.requests).clone()
    }

    pub fn last_request(&self) -> Option<HttpRequest> {
        lock(&self.requests).last().cloned()
    }

    pub fn request_count(&self) -> usize {
        lock(&self.requests).len()
    }

    fn record(&self, request: &HttpRequest) {
        lock(&self.requests).push(request.clone());
    }

    fn next(&self, request: &HttpRequest) -> Result<MockResponse, TransportError> {
        self.record(request);
        self.take_response(&request.url).ok_or_else(|| {
            TransportError::Request(format!(
                "MockTransport has no response queued for {} {}",
                request.method.as_str(),
                request.url
            ))
        })
    }
}

#[async_trait]
impl HttpTransport for MockTransport {
    async fn send(&self, request: HttpRequest) -> Result<HttpResponse, TransportError> {
        let response = self.next(&request)?;
        if response.delay_ms > 0 {
            tokio::time::sleep(Duration::from_millis(response.delay_ms)).await;
        }
        Ok(response.into_buffered())
    }

    async fn send_stream(
        &self,
        request: HttpRequest,
    ) -> Result<HttpResponseStream, TransportError> {
        let response = self.next(&request)?;
        if response.delay_ms > 0 {
            tokio::time::sleep(Duration::from_millis(response.delay_ms)).await;
        }
        Ok(HttpResponseStream::from_chunks(
            response.status,
            response.headers,
            response.chunks,
        ))
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        // A poisoned lock only means a previous holder panicked; the data is
        // still structurally intact and tests should keep running.
        Err(poisoned) => poisoned.into_inner(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::StreamExt as _;
    use serde_json::json;

    #[test]
    fn post_json_sets_content_type_and_body() {
        let body = json!({ "model": "gpt-6-luna" });
        let request = HttpRequest::post_json("https://api.openai.com/v1/responses", &body);
        assert_eq!(request.method, HttpMethod::Post);
        assert_eq!(request.header("content-type"), Some("application/json"));
        assert_eq!(request.header("Accept"), Some("application/json"));
        assert_eq!(request.json_body(), Some(body));
    }

    #[test]
    fn header_lookup_is_case_insensitive() {
        let request = HttpRequest::get("https://x.test").with_header("X-Test", "1");
        assert_eq!(request.header("x-test"), Some("1"));
        assert_eq!(request.header("missing"), None);
    }

    #[tokio::test]
    async fn mock_transport_records_requests_and_returns_queued_bodies() {
        let transport = MockTransport::new();
        transport.enqueue_json(&json!({ "ok": true }));
        let response = transport
            .send(HttpRequest::get("https://x.test/a"))
            .await
            .expect("mock response");
        assert_eq!(response.status, 200);
        assert_eq!(response.json_value(), Some(json!({ "ok": true })));
        assert_eq!(transport.request_count(), 1);
        assert_eq!(
            transport.last_request().map(|request| request.url),
            Some("https://x.test/a".to_string())
        );
    }

    #[tokio::test]
    async fn mock_transport_matchers_win_over_the_fifo_queue() {
        let transport = MockTransport::new();
        transport.enqueue_text(500, "queued");
        transport.enqueue_for(
            "opencode.ai/inference/go/v1/usage",
            MockResponse::json(&json!({"usage": {}})),
        );

        let matched = transport
            .send(HttpRequest::get(
                "https://opencode.ai/inference/go/v1/usage",
            ))
            .await
            .expect("matched");
        assert_eq!(matched.status, 200);
        let queued = transport
            .send(HttpRequest::get("https://elsewhere.test"))
            .await
            .expect("queued");
        assert_eq!(queued.status, 500);
    }

    #[tokio::test]
    async fn mock_transport_streams_chunks_in_order() {
        let transport = MockTransport::new();
        transport.enqueue(MockResponse::chunks(
            200,
            vec![b"data: one\n\n".to_vec(), b"data: two\n\n".to_vec()],
        ));
        let mut stream = transport
            .send_stream(HttpRequest::get("https://x.test/sse"))
            .await
            .expect("stream");
        let mut received = Vec::new();
        while let Some(chunk) = stream.body.next().await {
            received.extend_from_slice(&chunk.expect("chunk"));
        }
        assert_eq!(received, b"data: one\n\ndata: two\n\n");
    }

    #[tokio::test]
    async fn mock_transport_reports_a_missing_response() {
        let transport = MockTransport::new();
        let error = transport
            .send(HttpRequest::get("https://x.test/none"))
            .await
            .expect_err("no response queued");
        assert!(matches!(error, TransportError::Request(_)));
    }

    #[test]
    fn buffered_response_helpers() {
        let response = HttpResponse::json(200, &json!({ "a": 1 }));
        assert!(response.is_success());
        assert_eq!(response.text(), r#"{"a":1}"#);
        assert_eq!(response.header("content-type"), Some("application/json"));
        assert!(!HttpResponse::new(500, Vec::new()).is_success());
    }
}
