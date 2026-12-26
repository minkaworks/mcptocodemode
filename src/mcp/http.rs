//! Remote transports: streamable HTTP and legacy SSE, with OAuth bearer tokens.

use super::sse::Parser;
use super::{Channel, Incoming, Transport};
use crate::BoxFuture;
use crate::error::{Error, Kind, Result};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use tokio::sync::{mpsc, oneshot};

/// Supplies a bearer token and recovers from a 401.
pub trait Auth: Send + Sync {
    fn bearer(&self) -> Option<String>;
    /// Ok means try the request again. An error ends it.
    fn unauthorized(&self, resource_metadata: Option<String>) -> BoxFuture<'_, Result<()>>;
}

pub struct RemoteOptions {
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub auth: Option<Arc<dyn Auth>>,
}

fn base_headers(headers: &[(String, String)]) -> Result<HeaderMap> {
    let mut map = HeaderMap::new();
    for (name, value) in headers {
        let name = HeaderName::from_bytes(name.as_bytes()).map_err(|e| Error::new(format!("Invalid header {name}: {e}")))?;
        let value = HeaderValue::from_str(value).map_err(|e| Error::new(format!("Invalid header value: {e}")))?;
        map.insert(name, value);
    }
    Ok(map)
}

/// The `resource_metadata` parameter of a `WWW-Authenticate: Bearer` header.
pub fn resource_metadata(headers: &HeaderMap) -> Option<String> {
    let header = headers.get("www-authenticate")?.to_str().ok()?;
    let at = header.find("resource_metadata=")?;
    let rest = &header[at + "resource_metadata=".len()..];
    let value =
        if let Some(stripped) = rest.strip_prefix('"') { &stripped[..stripped.find('"')?] } else { rest.split([',', ' ']).next()? };
    Some(value.to_string())
}

struct Streamable {
    http: reqwest::Client,
    url: String,
    headers: HeaderMap,
    auth: Option<Arc<dyn Auth>>,
    session_id: Mutex<Option<String>>,
    protocol_version: Mutex<Option<String>>,
    incoming: mpsc::UnboundedSender<Incoming>,
    posts: Arc<Mutex<Posts>>,
}

/// The POSTs still open, and the requests whose stream ended while others were open.
#[derive(Default)]
struct Posts {
    open: usize,
    ended: Vec<Value>,
}

/// One POST and the stream it returned. An answer belongs on the stream of its own request, and this client neither
/// resumes a stream nor opens a GET one. A server that misroutes answers can still use another open POST, so a request
/// whose stream ended fails when the last open POST does.
struct OpenPost {
    posts: Arc<Mutex<Posts>>,
    incoming: mpsc::UnboundedSender<Incoming>,
}

impl OpenPost {
    fn new(posts: &Arc<Mutex<Posts>>, incoming: &mpsc::UnboundedSender<Incoming>) -> Self {
        posts.lock().unwrap().open += 1;
        OpenPost { posts: posts.clone(), incoming: incoming.clone() }
    }

    /// The stream answering request `id` ended, with its answer or without.
    fn stream_ended(&self, id: Value) {
        self.posts.lock().unwrap().ended.push(id);
    }
}

impl Drop for OpenPost {
    fn drop(&mut self) {
        let mut posts = self.posts.lock().unwrap();
        posts.open -= 1;
        if posts.open == 0 {
            for id in posts.ended.drain(..) {
                // Nobody waits for an id that was answered, so its error goes nowhere.
                let error = super::RpcError::new(-32000, STREAM_ENDED).to_json();
                let _ = self.incoming.send(Incoming::Message(json!({ "jsonrpc": "2.0", "id": id, "error": error })));
            }
        }
    }
}

const STREAM_ENDED: &str = "The server closed the response stream without an answer. The request may have run";

impl Streamable {
    async fn post(&self, message: &Value) -> Result<()> {
        let open = OpenPost::new(&self.posts, &self.incoming);
        let mut retried = false;
        loop {
            let mut request = self
                .http
                .post(&self.url)
                .headers(self.headers.clone())
                .header("content-type", "application/json")
                .header("accept", "application/json, text/event-stream")
                .body(message.to_string());
            if let Some(id) = self.session_id.lock().unwrap().clone() {
                request = request.header("mcp-session-id", id);
            }
            if let Some(version) = self.protocol_version.lock().unwrap().clone() {
                request = request.header("mcp-protocol-version", version);
            }
            if let Some(token) = self.auth.as_ref().and_then(|a| a.bearer()) {
                request = request.header("authorization", format!("Bearer {token}"));
            }
            let response = request.send().await.map_err(|e| Error::new(fetch_failed(&e)))?;
            if let Some(id) = response.headers().get("mcp-session-id").and_then(|v| v.to_str().ok()) {
                *self.session_id.lock().unwrap() = Some(id.to_string());
            }
            let status = response.status();
            if status.as_u16() == 401 {
                if let Some(auth) = &self.auth
                    && !retried
                {
                    let metadata = resource_metadata(response.headers());
                    auth.unauthorized(metadata).await?;
                    retried = true;
                    continue;
                }
                return Err(Error::with_kind("Unauthorized", Kind::Unauthorized));
            }
            if !status.is_success() {
                let text = response.text().await.unwrap_or_default();
                return Err(Error::new(format!("Streamable HTTP error: Error POSTing to endpoint: {text}")));
            }
            if status.as_u16() == 202 {
                return Ok(());
            }
            let content_type = response.headers().get("content-type").and_then(|v| v.to_str().ok()).unwrap_or_default().to_lowercase();
            if content_type.contains("text/event-stream") {
                let incoming = self.incoming.clone();
                let request = message.get("method").and(message.get("id")).cloned();
                tokio::spawn(async move {
                    read_events(response, incoming, None).await;
                    if let Some(id) = request {
                        open.stream_ended(id);
                    }
                });
                return Ok(());
            }
            if content_type.contains("application/json") {
                let text = response.text().await.map_err(|e| Error::new(e.to_string()))?;
                let value: Value = serde_json::from_str(&text).map_err(|e| Error::new(format!("Invalid JSON from server: {e}")))?;
                match value {
                    Value::Array(items) => items.into_iter().for_each(|item| {
                        let _ = self.incoming.send(Incoming::Message(item));
                    }),
                    other => {
                        let _ = self.incoming.send(Incoming::Message(other));
                    }
                }
                return Ok(());
            }
            // A notification answered with 200 and no body.
            return Ok(());
        }
    }
}

fn fetch_failed(error: &reqwest::Error) -> String {
    let mut text = error.to_string();
    let mut source = std::error::Error::source(error);
    while let Some(inner) = source {
        text = format!("{text}: {inner}");
        source = inner.source();
    }
    format!("fetch failed: {text}")
}

/// Read server-sent events and pass their JSON-RPC messages up. With
/// `endpoint`, the first `endpoint` event's data goes there (legacy SSE).
async fn read_events(
    mut response: reqwest::Response,
    incoming: mpsc::UnboundedSender<Incoming>,
    mut endpoint: Option<oneshot::Sender<String>>,
) {
    let legacy = endpoint.is_some();
    let mut parser = Parser::default();
    while let Ok(Some(chunk)) = response.chunk().await {
        for event in parser.push(&chunk) {
            if event.event == "endpoint" {
                if let Some(tx) = endpoint.take() {
                    let _ = tx.send(event.data);
                }
                continue;
            }
            if event.event != "message" {
                continue;
            }
            if let Ok(message) = serde_json::from_str::<Value>(&event.data) {
                let _ = incoming.send(Incoming::Message(message));
            }
        }
    }
    if legacy {
        // Legacy SSE: the stream is the connection.
        let _ = incoming.send(Incoming::Closed(super::peer::CONNECTION_CLOSED.into()));
    }
}

struct StreamableTransport(Arc<Streamable>);

impl Transport for StreamableTransport {
    fn send(&self, message: Value) -> BoxFuture<'_, Result<()>> {
        let inner = self.0.clone();
        Box::pin(async move { inner.post(&message).await })
    }

    fn close(&self) -> BoxFuture<'_, ()> {
        let _ = self.0.incoming.send(Incoming::Closed(super::peer::CONNECTION_CLOSED.into()));
        Box::pin(async {})
    }

    fn set_protocol_version(&self, version: &str) {
        *self.0.protocol_version.lock().unwrap() = Some(version.to_string());
    }
}

/// Streamable HTTP: every message is a POST, answers come back in its body.
pub fn streamable(options: RemoteOptions) -> Result<Channel> {
    url::Url::parse(&options.url).map_err(|_| Error::new("Invalid URL"))?;
    let (tx, rx) = mpsc::unbounded_channel();
    let inner = Streamable {
        http: crate::http_client(),
        url: options.url,
        headers: base_headers(&options.headers)?,
        auth: options.auth,
        session_id: Mutex::new(None),
        protocol_version: Mutex::new(None),
        incoming: tx,
        posts: Arc::default(),
    };
    Ok(Channel { transport: Arc::new(StreamableTransport(Arc::new(inner))), incoming: rx })
}

struct SseTransport {
    http: reqwest::Client,
    endpoint: String,
    headers: HeaderMap,
    auth: Option<Arc<dyn Auth>>,
    incoming: mpsc::UnboundedSender<Incoming>,
    reader: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl Transport for SseTransport {
    fn send(&self, message: Value) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move {
            let mut retried = false;
            loop {
                let mut request = self
                    .http
                    .post(&self.endpoint)
                    .headers(self.headers.clone())
                    .header("content-type", "application/json")
                    .body(message.to_string());
                if let Some(token) = self.auth.as_ref().and_then(|a| a.bearer()) {
                    request = request.header("authorization", format!("Bearer {token}"));
                }
                let response = request.send().await.map_err(|e| Error::new(fetch_failed(&e)))?;
                let status = response.status();
                if status.as_u16() == 401 {
                    if let Some(auth) = &self.auth
                        && !retried
                    {
                        auth.unauthorized(resource_metadata(response.headers())).await?;
                        retried = true;
                        continue;
                    }
                    return Err(Error::with_kind("Unauthorized", Kind::Unauthorized));
                }
                if !status.is_success() {
                    let text = response.text().await.unwrap_or_default();
                    return Err(Error::new(format!("Error POSTing to endpoint (HTTP {}): {text}", status.as_u16())));
                }
                return Ok(());
            }
        })
    }

    fn close(&self) -> BoxFuture<'_, ()> {
        if let Some(handle) = self.reader.lock().unwrap().take() {
            handle.abort();
        }
        let _ = self.incoming.send(Incoming::Closed(super::peer::CONNECTION_CLOSED.into()));
        Box::pin(async {})
    }
}

/// Legacy SSE: a GET stream carries answers, and an `endpoint` event says where to POST.
pub async fn sse(options: RemoteOptions) -> Result<Channel> {
    let url = url::Url::parse(&options.url).map_err(|_| Error::new("Invalid URL"))?;
    let http = crate::http_client();
    let headers = base_headers(&options.headers)?;
    let mut retried = false;
    let response = loop {
        let mut request = http.get(url.as_str()).headers(headers.clone()).header("accept", "text/event-stream");
        if let Some(token) = options.auth.as_ref().and_then(|a| a.bearer()) {
            request = request.header("authorization", format!("Bearer {token}"));
        }
        let response = request.send().await.map_err(|e| Error::new(format!("SSE error: {}", fetch_failed(&e))))?;
        let status = response.status();
        if status.as_u16() == 401 {
            if let Some(auth) = &options.auth
                && !retried
            {
                auth.unauthorized(resource_metadata(response.headers())).await?;
                retried = true;
                continue;
            }
            return Err(Error::with_kind("Unauthorized", Kind::Unauthorized));
        }
        if !status.is_success() {
            return Err(Error::new(format!("SSE error: Non-200 status code ({})", status.as_u16())));
        }
        break response;
    };
    let (tx, rx) = mpsc::unbounded_channel();
    let (endpoint_tx, endpoint_rx) = oneshot::channel();
    let reader = tokio::spawn(read_events(response, tx.clone(), Some(endpoint_tx)));
    let data = endpoint_rx.await.map_err(|_| Error::new("SSE error: the stream ended before the endpoint event"))?;
    let endpoint = url.join(&data).map_err(|_| Error::new(format!("Invalid endpoint URL: {data}")))?;
    if endpoint.origin() != url.origin() {
        reader.abort();
        return Err(Error::new(format!("Endpoint origin does not match connection origin: {}", endpoint.origin().ascii_serialization())));
    }
    Ok(Channel {
        transport: Arc::new(SseTransport {
            http,
            endpoint: endpoint.to_string(),
            headers,
            auth: options.auth,
            incoming: tx,
            reader: Mutex::new(Some(reader)),
        }),
        incoming: rx,
    })
}
