//! An MCP client over any transport.

use super::peer::{Kind, Peer, classify};
use super::{Channel, DEFAULT_REQUEST_TIMEOUT_MS, Incoming, LATEST_PROTOCOL_VERSION, RpcError, SUPPORTED_PROTOCOL_VERSIONS};
use crate::error::{Error, Result};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;

pub struct Client {
    peer: Arc<Peer>,
    pub server_info: Value,
    pub server_capabilities: Value,
    pub protocol_version: String,
}

fn timeout() -> Duration {
    Duration::from_millis(DEFAULT_REQUEST_TIMEOUT_MS)
}

/// Answers a request the server sends: method and params in, result out.
pub type RequestHandler = Arc<dyn Fn(String, Value) -> crate::BoxFuture<'static, std::result::Result<Value, RpcError>> + Send + Sync>;

impl Client {
    /// Run the handshake on a channel. The channel's reader keeps running until it closes.
    pub async fn connect(channel: Channel, name: &str, version: &str) -> Result<Client> {
        Client::connect_with(channel, name, version, json!({}), None).await
    }

    /// Like `connect`, declaring `capabilities` and answering server requests other than ping with `handler`.
    pub async fn connect_with(
        channel: Channel,
        name: &str,
        version: &str,
        capabilities: Value,
        handler: Option<RequestHandler>,
    ) -> Result<Client> {
        let Channel { transport, mut incoming } = channel;
        let peer = Peer::new(transport);
        let reader_peer = peer.clone();
        tokio::spawn(async move {
            while let Some(item) = incoming.recv().await {
                match item {
                    Incoming::Message(message) => match classify(message) {
                        Kind::Response { id, result } => reader_peer.resolve(&id, result),
                        Kind::Request { id, method, params } => {
                            let peer = reader_peer.clone();
                            let handler = handler.clone();
                            tokio::spawn(async move {
                                let answer = match (method.as_str(), handler) {
                                    ("ping", _) => Ok(json!({})),
                                    (_, Some(handler)) => handler(method, params).await,
                                    _ => Err(RpcError::method_not_found()),
                                };
                                peer.respond(id, answer).await
                            });
                        }
                        Kind::Notification { .. } | Kind::Invalid => {}
                    },
                    Incoming::Closed(reason) => {
                        reader_peer.close_with(&reason);
                        break;
                    }
                }
            }
            reader_peer.close_with(super::peer::CONNECTION_CLOSED);
        });
        let result = peer
            .request(
                "initialize",
                Some(json!({
                    "protocolVersion": LATEST_PROTOCOL_VERSION,
                    "capabilities": capabilities,
                    "clientInfo": { "name": name, "version": version }
                })),
                timeout(),
            )
            .await;
        let result = match result {
            Ok(result) => result,
            Err(error) => {
                peer.transport().close().await;
                return Err(error);
            }
        };
        let version = result.get("protocolVersion").and_then(Value::as_str).unwrap_or_default().to_string();
        if !SUPPORTED_PROTOCOL_VERSIONS.contains(&version.as_str()) {
            peer.transport().close().await;
            return Err(Error::new(format!("Server's protocol version is not supported: {version}")));
        }
        peer.transport().set_protocol_version(&version);
        peer.notify("notifications/initialized", None).await?;
        Ok(Client {
            peer,
            server_info: result.get("serverInfo").cloned().unwrap_or(Value::Null),
            server_capabilities: result.get("capabilities").cloned().unwrap_or(Value::Null),
            protocol_version: version,
        })
    }

    pub fn server_name(&self) -> Option<&str> {
        self.server_info.get("name").and_then(Value::as_str)
    }

    pub async fn request(&self, method: &str, params: Option<Value>) -> Result<Value> {
        self.peer.request(method, params, timeout()).await
    }

    /// Every page of a list method, stopping at a repeated cursor.
    pub async fn list_all(&self, method: &str, field: &str) -> Result<Vec<Value>> {
        let mut items = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let mut cursor: Option<String> = None;
        loop {
            if let Some(c) = &cursor {
                if !seen.insert(c.clone()) {
                    break;
                }
            }
            let params = cursor.as_ref().map(|c| json!({ "cursor": c }));
            let page = self.request(method, params).await?;
            if let Some(list) = page.get(field).and_then(Value::as_array) {
                items.extend(list.iter().cloned());
            }
            cursor = page.get("nextCursor").and_then(Value::as_str).map(str::to_string);
            if cursor.is_none() {
                break;
            }
        }
        Ok(items)
    }

    pub async fn call_tool(&self, name: &str, arguments: &serde_json::Map<String, Value>) -> Result<Value> {
        self.request("tools/call", Some(json!({ "name": name, "arguments": arguments }))).await
    }

    pub fn is_closed(&self) -> bool {
        self.peer.is_closed()
    }

    pub async fn close(&self) {
        self.peer.transport().close().await;
        self.peer.close_with(super::peer::CONNECTION_CLOSED);
    }
}
