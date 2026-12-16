//! A small MCP implementation: JSON-RPC 2.0 over stdio, streamable HTTP, and
//! legacy SSE, with the client and server parts this crate needs.

pub mod client;
pub mod http;
pub mod memory;
pub mod peer;
pub mod server;
pub mod sse;
pub mod stdio;

use crate::BoxFuture;
use crate::error::Result;
use serde_json::Value;
use std::sync::Arc;
use tokio::sync::mpsc;

/// The protocol version this side asks for first.
pub const LATEST_PROTOCOL_VERSION: &str = "2025-11-25";
pub const SUPPORTED_PROTOCOL_VERSIONS: [&str; 5] = ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05", "2024-10-07"];
/// How long one request may wait for its answer, as in the TypeScript SDK.
pub const DEFAULT_REQUEST_TIMEOUT_MS: u64 = 60_000;

/// What a transport hands up: a message, or the end of the connection.
#[derive(Debug)]
pub enum Incoming {
    Message(Value),
    Closed(String),
}

pub trait Transport: Send + Sync {
    fn send(&self, message: Value) -> BoxFuture<'_, Result<()>>;
    fn close(&self) -> BoxFuture<'_, ()>;
    /// Called once the handshake settles the version. HTTP sends it as a header.
    fn set_protocol_version(&self, _version: &str) {}
}

/// A connected transport and the messages coming in on it.
pub struct Channel {
    pub transport: Arc<dyn Transport>,
    pub incoming: mpsc::UnboundedReceiver<Incoming>,
}

/// A JSON-RPC error object.
#[derive(Debug, Clone)]
pub struct RpcError {
    pub code: i64,
    pub message: String,
    pub data: Option<Value>,
}

impl RpcError {
    pub fn new(code: i64, message: impl Into<String>) -> Self {
        RpcError { code, message: message.into(), data: None }
    }
    pub fn method_not_found() -> Self {
        RpcError::new(-32601, "Method not found")
    }
    pub fn invalid_params(message: impl Into<String>) -> Self {
        RpcError::new(-32602, message)
    }
    pub fn to_json(&self) -> Value {
        let mut out = serde_json::json!({ "code": self.code, "message": self.message });
        if let Some(data) = &self.data {
            out["data"] = data.clone();
        }
        out
    }
    /// How the TypeScript SDK words an error it received: `MCP error -32602: ...`.
    pub fn display(&self) -> String {
        format!("MCP error {}: {}", self.code, self.message)
    }
}
