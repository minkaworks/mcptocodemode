//! The serving side: answer requests from one client on a channel.

use super::peer::{Kind, Peer, classify};
use super::{Channel, Incoming, LATEST_PROTOCOL_VERSION, RpcError, SUPPORTED_PROTOCOL_VERSIONS};
use crate::BoxFuture;
use serde_json::{Value, json};
use std::sync::{Arc, OnceLock};

/// What one connected client told us in its handshake, and a way to ask it things.
pub struct Session {
    pub peer: Arc<Peer>,
    pub client_capabilities: OnceLock<Value>,
}

impl Session {
    pub fn can_elicit(&self) -> bool {
        self.client_capabilities.get().and_then(|c| c.get("elicitation")).is_some_and(|e| !e.is_null())
    }
}

pub trait Handler: Send + Sync + 'static {
    fn server_info(&self) -> Value;
    fn capabilities(&self) -> Value;
    /// Any request but initialize and ping.
    fn handle(&self, session: Arc<Session>, method: String, params: Value) -> BoxFuture<'static, Result<Value, RpcError>>;
}

/// Serve until the channel closes.
pub async fn serve(channel: Channel, handler: Arc<dyn Handler>) {
    let Channel { transport, mut incoming } = channel;
    let session = Arc::new(Session { peer: Peer::new(transport), client_capabilities: OnceLock::new() });
    while let Some(item) = incoming.recv().await {
        let message = match item {
            Incoming::Message(message) => message,
            Incoming::Closed(_) => break,
        };
        match classify(message) {
            Kind::Request { id, method, params } => {
                let session = session.clone();
                let handler = handler.clone();
                tokio::spawn(async move {
                    let answer = match method.as_str() {
                        "initialize" => {
                            let _ = session.client_capabilities.set(params.get("capabilities").cloned().unwrap_or(json!({})));
                            let requested = params.get("protocolVersion").and_then(Value::as_str).unwrap_or_default();
                            let version =
                                if SUPPORTED_PROTOCOL_VERSIONS.contains(&requested) { requested } else { LATEST_PROTOCOL_VERSION };
                            Ok(json!({
                                "protocolVersion": version,
                                "capabilities": handler.capabilities(),
                                "serverInfo": handler.server_info(),
                            }))
                        }
                        "ping" => Ok(json!({})),
                        _ => handler.handle(session.clone(), method, params).await,
                    };
                    session.peer.respond(id, answer).await;
                });
            }
            Kind::Response { id, result } => session.peer.resolve(&id, result),
            Kind::Notification { .. } | Kind::Invalid => {}
        }
    }
    session.peer.close_with(super::peer::CONNECTION_CLOSED);
}
