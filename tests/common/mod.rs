//! Shared helpers for the integration tests.
#![allow(dead_code)]

use mcptocodemode::BoxFuture;
use mcptocodemode::catalog::catalog_from_servers;
use mcptocodemode::codemode::{CodeMode, CodeModeOptions, RawDispatcher};
use mcptocodemode::config::{ServerSpec, Transport};
use mcptocodemode::types::{ListedTool, SharedCatalog, ToolCall, shared};
use mcptocodemode::upstream::UpstreamPool;
use serde_json::Value;
use std::sync::Arc;

pub const BIN: &str = env!("CARGO_BIN_EXE_mcptocodemode");

pub fn tools(list: Value) -> Vec<ListedTool> {
    list.as_array().unwrap().iter().filter_map(ListedTool::from_value).collect()
}

pub fn catalog(groups: Vec<(&str, Value)>) -> SharedCatalog {
    let groups: Vec<(&str, Vec<ListedTool>)> = groups.into_iter().map(|(name, list)| (name, tools(list))).collect();
    shared(catalog_from_servers(&groups))
}

/// A CodeMode whose calls go to `f`.
pub fn mode<F>(catalog: SharedCatalog, f: F, options: CodeModeOptions) -> CodeMode
where
    F: Fn(ToolCall) -> BoxFuture<'static, Result<Value, String>> + Send + Sync + 'static,
{
    let f = Arc::new(f);
    let dispatcher: RawDispatcher = Arc::new(move |call, _blobs| f(call));
    CodeMode::new(catalog, dispatcher, options)
}

/// A CodeMode that calls the pool.
pub fn pool_mode(pool: &UpstreamPool, max: u64) -> CodeMode {
    let catalog = pool.catalog();
    let pool = pool.clone();
    let dispatcher: RawDispatcher = Arc::new(move |call, blobs| {
        let pool = pool.clone();
        Box::pin(async move { pool.call(&call, max, Some(&blobs)).await.map_err(|e| e.message) })
    });
    CodeMode::new(catalog, dispatcher, CodeModeOptions::default())
}

/// A stdio server built into the binary: tiny, self, silent, or exit.
pub fn fixture(name: &str, kind: &str) -> ServerSpec {
    ServerSpec {
        name: name.into(),
        command: Some(BIN.into()),
        args: Some(vec!["test-fixture".into(), kind.into()]),
        env: None,
        cwd: None,
        url: None,
        headers: None,
        transport: Transport::Stdio,
    }
}

pub fn tiny() -> ServerSpec {
    fixture("tiny", "tiny")
}

pub fn names(pool: &UpstreamPool) -> Vec<String> {
    pool.catalog().read().unwrap().servers.iter().map(|s| s.name.clone()).collect()
}

pub fn ok(value: &Value) -> Result<Value, String> {
    Ok(value.clone())
}
