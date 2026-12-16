//! Two transports joined in memory, for the offline demo and tests.

use super::{Channel, Incoming, Transport};
use crate::BoxFuture;
use crate::error::{Error, Result};
use serde_json::Value;
use std::sync::Mutex;
use tokio::sync::mpsc;

struct MemoryTransport {
    peer: Mutex<Option<mpsc::UnboundedSender<Incoming>>>,
}

impl Transport for MemoryTransport {
    fn send(&self, message: Value) -> BoxFuture<'_, Result<()>> {
        let result = match self.peer.lock().unwrap().as_ref() {
            Some(tx) => tx.send(Incoming::Message(message)).map_err(|_| Error::new("Not connected")),
            None => Err(Error::new("Not connected")),
        };
        Box::pin(async move { result })
    }

    fn close(&self) -> BoxFuture<'_, ()> {
        if let Some(tx) = self.peer.lock().unwrap().take() {
            let _ = tx.send(Incoming::Closed(super::peer::CONNECTION_CLOSED.into()));
        }
        Box::pin(async {})
    }
}

/// A client channel and a server channel that talk to each other.
pub fn linked_pair() -> (Channel, Channel) {
    let (to_a, from_b) = mpsc::unbounded_channel();
    let (to_b, from_a) = mpsc::unbounded_channel();
    let a = Channel { transport: std::sync::Arc::new(MemoryTransport { peer: Mutex::new(Some(to_b)) }), incoming: from_b };
    let b = Channel { transport: std::sync::Arc::new(MemoryTransport { peer: Mutex::new(Some(to_a)) }), incoming: from_a };
    (a, b)
}
