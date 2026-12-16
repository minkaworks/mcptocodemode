//! Request and response bookkeeping shared by the client and the server.

use super::{Incoming, RpcError, Transport};
use crate::error::{Error, Result};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::oneshot;

type Waiter = oneshot::Sender<std::result::Result<Value, RpcError>>;

pub struct Peer {
    transport: Arc<dyn Transport>,
    pending: Mutex<HashMap<String, Waiter>>,
    next_id: AtomicI64,
    closed: Mutex<Option<String>>,
}

/// A message, sorted by what it is.
pub enum Kind {
    Request { id: Value, method: String, params: Value },
    Notification { method: String, params: Value },
    Response { id: Value, result: std::result::Result<Value, RpcError> },
    Invalid,
}

pub fn classify(message: Value) -> Kind {
    let Value::Object(mut map) = message else { return Kind::Invalid };
    let method = map.get("method").and_then(Value::as_str).map(str::to_string);
    let id = map.remove("id");
    match (method, id) {
        (Some(method), Some(id)) if !id.is_null() => Kind::Request { id, method, params: map.remove("params").unwrap_or(Value::Null) },
        (Some(method), _) => Kind::Notification { method, params: map.remove("params").unwrap_or(Value::Null) },
        (None, Some(id)) => {
            if let Some(error) = map.remove("error") {
                let code = error.get("code").and_then(Value::as_i64).unwrap_or(-32603);
                let message = error.get("message").and_then(Value::as_str).unwrap_or("Unknown error").to_string();
                Kind::Response { id, result: Err(RpcError { code, message, data: error.get("data").cloned() }) }
            } else {
                Kind::Response { id, result: Ok(map.remove("result").unwrap_or(Value::Null)) }
            }
        }
        _ => Kind::Invalid,
    }
}

fn id_key(id: &Value) -> String {
    id.to_string()
}

impl Peer {
    pub fn new(transport: Arc<dyn Transport>) -> Arc<Self> {
        Arc::new(Peer { transport, pending: Mutex::new(HashMap::new()), next_id: AtomicI64::new(0), closed: Mutex::new(None) })
    }

    pub fn transport(&self) -> &Arc<dyn Transport> {
        &self.transport
    }

    /// Send a request and wait for its answer, at most `timeout`.
    pub async fn request(&self, method: &str, params: Option<Value>, timeout: Duration) -> Result<Value> {
        if let Some(reason) = self.closed.lock().unwrap().clone() {
            return Err(Error::new(RpcError::new(-32000, reason).display()));
        }
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap().insert(id_key(&json!(id)), tx);
        let mut message = json!({ "jsonrpc": "2.0", "id": id, "method": method });
        if let Some(params) = params {
            message["params"] = params;
        }
        if let Err(error) = self.transport.send(message).await {
            self.pending.lock().unwrap().remove(&id_key(&json!(id)));
            return Err(error);
        }
        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(Ok(value))) => Ok(value),
            Ok(Ok(Err(error))) => Err(Error::new(error.display())),
            Ok(Err(_)) => Err(Error::new(RpcError::new(-32000, "Connection closed").display())),
            Err(_) => {
                self.pending.lock().unwrap().remove(&id_key(&json!(id)));
                let _ = self.notify("notifications/cancelled", Some(json!({ "requestId": id, "reason": "Request timed out" }))).await;
                Err(Error::new(RpcError::new(-32001, "Request timed out").display()))
            }
        }
    }

    pub async fn notify(&self, method: &str, params: Option<Value>) -> Result<()> {
        let mut message = json!({ "jsonrpc": "2.0", "method": method });
        if let Some(params) = params {
            message["params"] = params;
        }
        self.transport.send(message).await
    }

    pub async fn respond(&self, id: Value, result: std::result::Result<Value, RpcError>) {
        let message = match result {
            // The key order the TypeScript SDK writes.
            Ok(result) => json!({ "result": result, "jsonrpc": "2.0", "id": id }),
            Err(error) => json!({ "jsonrpc": "2.0", "id": id, "error": error.to_json() }),
        };
        let _ = self.transport.send(message).await;
    }

    /// Route an answer to the request waiting for it.
    pub fn resolve(&self, id: &Value, result: std::result::Result<Value, RpcError>) {
        if let Some(waiter) = self.pending.lock().unwrap().remove(&id_key(id)) {
            let _ = waiter.send(result);
        }
    }

    /// The connection ended. Every waiting request fails.
    pub fn close_with(&self, reason: &str) {
        *self.closed.lock().unwrap() = Some(reason.to_string());
        let waiters: Vec<Waiter> = self.pending.lock().unwrap().drain().map(|(_, w)| w).collect();
        for waiter in waiters {
            let _ = waiter.send(Err(RpcError::new(-32000, reason)));
        }
    }

    pub fn is_closed(&self) -> bool {
        self.closed.lock().unwrap().is_some()
    }
}

/// Text for a closed connection, matching the TypeScript SDK.
pub const CONNECTION_CLOSED: &str = "Connection closed";

pub fn closed_reason(incoming: &Incoming) -> Option<&str> {
    match incoming {
        Incoming::Closed(reason) => Some(reason.as_str()),
        _ => None,
    }
}
