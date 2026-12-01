//! HTTP transport used by the MCP JSON-RPC client.
//!
//! The client only needs one operation: POST a JSON body with headers and a
//! timeout, then read the status, headers and body. Keeping that minimal makes
//! the protocol logic testable without a socket: [`MockTransport`] replays a
//! deterministic queue of responses, records every request and can simulate a
//! timeout or a caller abort.

use std::collections::VecDeque;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use tokio::sync::watch;

/// One request handed to a transport.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpRequest {
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: String,
    /// Request timeout in milliseconds (the client defaults to 30 s).
    pub timeout_ms: u64,
}

impl HttpRequest {
    /// Builds a request with no headers; callers add them in order.
    pub fn new(url: impl Into<String>, body: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            headers: Vec::new(),
            body: body.into(),
            timeout_ms: covenant_core::mcp::DEFAULT_MCP_TIMEOUT_MS,
        }
    }

    /// Sets (or replaces, case-insensitively) one header.
    pub fn set_header(&mut self, name: impl Into<String>, value: impl Into<String>) {
        set_header(&mut self.headers, name.into(), value.into());
    }

    /// A header value, matched case-insensitively.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(header, _)| header.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

/// One response returned by a transport.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: String,
}

impl HttpResponse {
    pub fn new(
        status: u16,
        headers: Vec<(String, String)>,
        body: impl Into<String>,
    ) -> Self {
        Self {
            status,
            headers,
            body: body.into(),
        }
    }

    /// A response header, matched case-insensitively.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(header, _)| header.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    /// `response.ok` in the TypeScript client: 200..=299.
    pub fn is_success(&self) -> bool {
        (200..300).contains(&self.status)
    }
}

/// Transport failures. User-visible strings match the TypeScript client where
/// it has an equivalent.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum McpTransportError {
    #[error("MCP request timed out after {0}ms.")]
    Timeout(u64),
    #[error("The request was cancelled.")]
    Cancelled,
    #[error("{0}")]
    Http(String),
    #[error("Invalid MCP request header: {0}")]
    InvalidHeader(String),
}

/// A cloneable cancellation signal.
///
/// The token is shared by every clone; [`CancelToken::cancel`] wakes all
/// pending [`CancelToken::cancelled`] futures. A standalone token (the
/// `Default`) can never fire, which is what requests without a caller signal
/// use.
#[derive(Clone)]
pub struct CancelToken {
    sender: Arc<watch::Sender<bool>>,
    receiver: watch::Receiver<bool>,
}

impl fmt::Debug for CancelToken {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CancelToken")
            .field("cancelled", &self.is_cancelled())
            .finish()
    }
}

impl Default for CancelToken {
    fn default() -> Self {
        Self::new()
    }
}

impl CancelToken {
    pub fn new() -> Self {
        let (sender, receiver) = watch::channel(false);
        Self {
            sender: Arc::new(sender),
            receiver,
        }
    }

    /// Requests cancellation. Idempotent.
    pub fn cancel(&self) {
        let _ = self.sender.send(true);
    }

    pub fn is_cancelled(&self) -> bool {
        *self.receiver.borrow()
    }

    /// Resolves as soon as the token is cancelled.
    pub async fn cancelled(&self) {
        let mut receiver = self.receiver.clone();
        if *receiver.borrow() {
            return;
        }
        while receiver.changed().await.is_ok() {
            if *receiver.borrow() {
                return;
            }
        }
    }
}

/// The boxed future returned by [`McpTransport::post`].
pub type TransportFuture<'a> =
    Pin<Box<dyn Future<Output = Result<HttpResponse, McpTransportError>> + Send + 'a>>;

/// Performs one HTTP POST. Implementations must honour `timeout_ms` and
/// `cancel`, and must not log request headers (they can carry credentials).
pub trait McpTransport: Send + Sync {
    fn post<'a>(&'a self, request: HttpRequest, cancel: CancelToken) -> TransportFuture<'a>;
}

/// Production transport backed by `reqwest`.
pub struct ReqwestTransport {
    client: reqwest::Client,
}

impl ReqwestTransport {
    /// Builds a default client (rustls, no implicit timeout — the per-request
    /// timeout is enforced by [`McpTransport::post`]).
    pub fn new() -> Result<Self, McpTransportError> {
        let client = reqwest::Client::builder()
            .build()
            .map_err(|error| McpTransportError::Http(error.to_string()))?;
        Ok(Self { client })
    }

    /// Wraps a caller-configured client (proxy, TLS policy, connection pool).
    pub fn with_client(client: reqwest::Client) -> Self {
        Self { client }
    }
}

impl fmt::Debug for ReqwestTransport {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("ReqwestTransport")
    }
}

impl McpTransport for ReqwestTransport {
    fn post<'a>(&'a self, request: HttpRequest, cancel: CancelToken) -> TransportFuture<'a> {
        Box::pin(async move {
            if cancel.is_cancelled() {
                return Err(McpTransportError::Cancelled);
            }

            let timeout_ms = request.timeout_ms;
            let mut builder = self.client.post(&request.url);
            for (name, value) in &request.headers {
                let header_name = reqwest::header::HeaderName::from_bytes(name.as_bytes())
                    .map_err(|_| McpTransportError::InvalidHeader(name.clone()))?;
                let header_value = reqwest::header::HeaderValue::from_str(value)
                    .map_err(|_| McpTransportError::InvalidHeader(name.clone()))?;
                builder = builder.header(header_name, header_value);
            }

            let exchange = async move {
                let response = builder
                    .body(request.body)
                    .send()
                    .await
                    .map_err(|error| McpTransportError::Http(error.to_string()))?;
                let status = response.status().as_u16();
                let headers = response
                    .headers()
                    .iter()
                    .filter_map(|(name, value)| {
                        value
                            .to_str()
                            .ok()
                            .map(|value| (name.as_str().to_owned(), value.to_owned()))
                    })
                    .collect();
                let body = response
                    .text()
                    .await
                    .map_err(|error| McpTransportError::Http(error.to_string()))?;
                Ok(HttpResponse {
                    status,
                    headers,
                    body,
                })
            };

            tokio::select! {
                _ = cancel.cancelled() => Err(McpTransportError::Cancelled),
                outcome = tokio::time::timeout(Duration::from_millis(timeout_ms), exchange) => {
                    match outcome {
                        Ok(result) => result,
                        Err(_) => Err(McpTransportError::Timeout(timeout_ms)),
                    }
                }
            }
        })
    }
}

/// One scripted reply for [`MockTransport`].
pub enum MockReply {
    /// A fully specified response.
    Response(HttpResponse),
    /// Simulates the request timeout.
    Timeout,
    /// Simulates an abort while the request is in flight.
    Cancelled,
    /// Simulates a closed connection / client failure.
    Closed(String),
    /// Builds the response from the recorded request (used to echo the
    /// JSON-RPC id in SSE tests).
    Dynamic(Arc<dyn Fn(&HttpRequest) -> HttpResponse + Send + Sync>),
}

impl fmt::Debug for MockReply {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MockReply::Response(response) => formatter
                .debug_tuple("Response")
                .field(&response.status)
                .finish(),
            MockReply::Timeout => formatter.write_str("Timeout"),
            MockReply::Cancelled => formatter.write_str("Cancelled"),
            MockReply::Closed(message) => formatter.debug_tuple("Closed").field(message).finish(),
            MockReply::Dynamic(_) => formatter.write_str("Dynamic(..)"),
        }
    }
}

impl MockReply {
    /// A 200 JSON response.
    pub fn json(body: impl Into<String>) -> Self {
        Self::json_status(200, body)
    }

    /// A JSON response with a specific status.
    pub fn json_status(status: u16, body: impl Into<String>) -> Self {
        Self::Response(HttpResponse::new(
            status,
            vec![("content-type".to_owned(), "application/json".to_owned())],
            body,
        ))
    }

    /// A 200 `text/event-stream` response.
    pub fn sse(body: impl Into<String>) -> Self {
        Self::Response(HttpResponse::new(
            200,
            vec![(
                "content-type".to_owned(),
                "text/event-stream".to_owned(),
            )],
            body,
        ))
    }

    /// A response with no body (notifications usually answer 202).
    pub fn empty(status: u16) -> Self {
        Self::Response(HttpResponse::new(status, Vec::new(), String::new()))
    }

    /// A response with explicit headers.
    pub fn raw(status: u16, headers: Vec<(String, String)>, body: impl Into<String>) -> Self {
        Self::Response(HttpResponse::new(status, headers, body))
    }

    /// A response built from the outgoing request.
    pub fn dynamic(
        build: impl Fn(&HttpRequest) -> HttpResponse + Send + Sync + 'static,
    ) -> Self {
        Self::Dynamic(Arc::new(build))
    }

    pub fn timeout() -> Self {
        Self::Timeout
    }

    /// A mid-flight abort.
    pub fn cancelled() -> Self {
        Self::Cancelled
    }

    pub fn closed(message: impl Into<String>) -> Self {
        Self::Closed(message.into())
    }
}

/// Every request seen by a [`MockTransport`], including cancelled attempts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedRequest {
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: String,
    pub timeout_ms: u64,
    pub cancelled_before_send: bool,
}

impl RecordedRequest {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(header, _)| header.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    /// The request body as JSON, when it is valid JSON.
    pub fn json(&self) -> Option<serde_json::Value> {
        serde_json::from_str(&self.body).ok()
    }
}

/// Deterministic in-memory transport for tests.
#[derive(Debug, Default)]
pub struct MockTransport {
    replies: Mutex<VecDeque<MockReply>>,
    requests: Mutex<Vec<RecordedRequest>>,
}

impl MockTransport {
    /// Builds a transport that will answer in queue order.
    pub fn new(replies: Vec<MockReply>) -> Self {
        Self {
            replies: Mutex::new(replies.into()),
            requests: Mutex::new(Vec::new()),
        }
    }

    /// Appends a reply to the queue.
    pub fn queue(&self, reply: MockReply) {
        self.replies.lock().push_back(reply);
    }

    pub fn queue_many(&self, replies: impl IntoIterator<Item = MockReply>) {
        self.replies.lock().extend(replies);
    }

    pub fn requests(&self) -> Vec<RecordedRequest> {
        self.requests.lock().clone()
    }

    pub fn request_count(&self) -> usize {
        self.requests.lock().len()
    }

    pub fn pending_replies(&self) -> usize {
        self.replies.lock().len()
    }
}

impl McpTransport for MockTransport {
    fn post<'a>(&'a self, request: HttpRequest, cancel: CancelToken) -> TransportFuture<'a> {
        Box::pin(async move {
            let cancelled_before_send = cancel.is_cancelled();
            self.requests.lock().push(RecordedRequest {
                url: request.url.clone(),
                headers: request.headers.clone(),
                body: request.body.clone(),
                timeout_ms: request.timeout_ms,
                cancelled_before_send,
            });
            if cancelled_before_send {
                return Err(McpTransportError::Cancelled);
            }

            let reply = self.replies.lock().pop_front();
            match reply {
                Some(MockReply::Response(response)) => Ok(response),
                Some(MockReply::Timeout) => Err(McpTransportError::Timeout(request.timeout_ms)),
                Some(MockReply::Cancelled) => Err(McpTransportError::Cancelled),
                Some(MockReply::Closed(message)) => Err(McpTransportError::Http(message)),
                Some(MockReply::Dynamic(build)) => Ok(build(&request)),
                None => Err(McpTransportError::Http(
                    "MockTransport has no queued response.".to_owned(),
                )),
            }
        })
    }
}

/// Inserts `name` (replacing any existing header with the same name).
pub(crate) fn set_header(headers: &mut Vec<(String, String)>, name: String, value: String) {
    if let Some(existing) = headers
        .iter_mut()
        .find(|(header, _)| header.eq_ignore_ascii_case(&name))
    {
        existing.1 = value;
    } else {
        headers.push((name, value));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request() -> HttpRequest {
        HttpRequest {
            url: "https://example.com/mcp".to_owned(),
            headers: vec![("x-test".to_owned(), "1".to_owned())],
            body: r#"{"jsonrpc":"2.0"}"#.to_owned(),
            timeout_ms: 1_234,
        }
    }

    #[tokio::test]
    async fn mock_transport_records_the_request() {
        let transport = MockTransport::new(vec![MockReply::json(r#"{"ok":true}"#)]);
        let response = transport
            .post(request(), CancelToken::new())
            .await
            .unwrap_or_else(|error| panic!("{error}"));

        assert_eq!(response.status, 200);
        assert_eq!(response.body, r#"{"ok":true}"#);
        let requests = transport.requests();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].url, "https://example.com/mcp");
        assert_eq!(requests[0].header("X-Test"), Some("1"));
        assert_eq!(requests[0].timeout_ms, 1_234);
        assert!(!requests[0].cancelled_before_send);
    }

    #[tokio::test]
    async fn mock_transport_replays_replies_in_order() {
        let transport = MockTransport::new(vec![
            MockReply::json_status(201, "first"),
            MockReply::json_status(202, "second"),
        ]);
        let first = transport
            .post(request(), CancelToken::new())
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        let second = transport
            .post(request(), CancelToken::new())
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!((first.status, first.body.as_str()), (201, "first"));
        assert_eq!((second.status, second.body.as_str()), (202, "second"));
        assert_eq!(transport.pending_replies(), 0);
    }

    #[tokio::test]
    async fn mock_transport_fails_when_the_queue_is_empty() {
        let transport = MockTransport::default();
        let error = transport
            .post(request(), CancelToken::new())
            .await
            .unwrap_err();
        assert_eq!(
            error,
            McpTransportError::Http("MockTransport has no queued response.".to_owned())
        );
        assert_eq!(transport.request_count(), 1);
    }

    #[tokio::test]
    async fn mock_transport_simulates_a_timeout() {
        let transport = MockTransport::new(vec![MockReply::timeout()]);
        let error = transport
            .post(request(), CancelToken::new())
            .await
            .unwrap_err();
        assert_eq!(error, McpTransportError::Timeout(1_234));
        assert_eq!(error.to_string(), "MCP request timed out after 1234ms.");
    }

    #[tokio::test]
    async fn mock_transport_simulates_a_mid_flight_abort() {
        let transport = MockTransport::new(vec![MockReply::cancelled()]);
        let error = transport
            .post(request(), CancelToken::new())
            .await
            .unwrap_err();
        assert_eq!(error, McpTransportError::Cancelled);
        assert_eq!(transport.request_count(), 1);
    }

    #[tokio::test]
    async fn mock_transport_honours_an_already_cancelled_token() {
        let transport = MockTransport::new(vec![MockReply::json("{}")]);
        let cancel = CancelToken::new();
        cancel.cancel();

        let error = transport
            .post(request(), cancel.clone())
            .await
            .unwrap_err();
        assert_eq!(error, McpTransportError::Cancelled);
        assert!(cancel.is_cancelled());
        assert_eq!(transport.pending_replies(), 1, "the reply is not consumed");
        assert!(transport.requests()[0].cancelled_before_send);
    }

    #[tokio::test]
    async fn mock_transport_can_build_a_response_from_the_request() {
        let transport = MockTransport::new(vec![MockReply::dynamic(|request| {
            HttpResponse::new(200, Vec::new(), request.body.clone())
        })]);
        let response = transport
            .post(request(), CancelToken::new())
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(response.body, r#"{"jsonrpc":"2.0"}"#);
    }

    #[test]
    fn response_headers_are_case_insensitive() {
        let response = HttpResponse::new(
            200,
            vec![("Mcp-Session-Id".to_owned(), "session-1".to_owned())],
            "",
        );
        assert_eq!(response.header("mcp-session-id"), Some("session-1"));
        assert_eq!(response.header("missing"), None);
    }

    #[test]
    fn success_matches_the_fetch_ok_range() {
        assert!(HttpResponse::new(200, Vec::new(), "").is_success());
        assert!(HttpResponse::new(299, Vec::new(), "").is_success());
        assert!(!HttpResponse::new(300, Vec::new(), "").is_success());
        assert!(!HttpResponse::new(404, Vec::new(), "").is_success());
    }

    #[test]
    fn set_header_replaces_case_insensitively() {
        let mut headers = vec![("Content-Type".to_owned(), "text/plain".to_owned())];
        set_header(&mut headers, "content-type".to_owned(), "application/json".to_owned());
        assert_eq!(
            headers,
            vec![("Content-Type".to_owned(), "application/json".to_owned())]
        );
    }

    #[tokio::test]
    async fn cancelled_token_wakes_pending_waiters() {
        let cancel = CancelToken::new();
        let waiter = cancel.clone();
        let task = tokio::spawn(async move {
            waiter.cancelled().await;
            waiter.is_cancelled()
        });
        cancel.cancel();
        assert_eq!(task.await.unwrap_or(false), true);
    }
}
