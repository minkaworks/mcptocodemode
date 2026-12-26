//! One session: a sandbox isolate kept across `execute` calls and the blob
//! handles its runs produced. Both are dropped on reset and on `close()`.

use crate::BoxFuture;
use crate::blobs::BlobStore;
use crate::describe::{describe_target, render_sdk};
use crate::policy::BeforeCall;
use crate::sandbox::{Dispatcher, SandboxSession, SessionOptions, WaitFor};
use crate::search::{SearchOptions, search_catalog};
use crate::types::{ExecuteResult, Limits, PartialLimits, SharedCatalog};
use serde_json::{Map, Value};
use std::sync::{Arc, Mutex};

/// Registry servers matching a query, listed by search as `available`.
pub type Discoverer = Arc<dyn Fn(String) -> BoxFuture<'static, Result<Vec<Value>, String>> + Send + Sync>;

#[derive(Clone, Default)]
pub struct CodeModeOptions {
    pub limits: PartialLimits,
    pub before_call: Option<BeforeCall>,
    pub discover: Option<Discoverer>,
    /// Install one registry server by name, after a person confirms. Backs `codemode.install`.
    pub install: Option<crate::sandbox::Installer>,
    /// Waits for servers that are still connecting. Without it the catalog is used as it is.
    pub wait_for: Option<WaitFor>,
}

/// Runs a call with blob handles already expanded.
pub type RawDispatcher =
    Arc<dyn Fn(crate::types::ToolCall, Arc<Mutex<BlobStore>>) -> BoxFuture<'static, Result<Value, String>> + Send + Sync>;

pub struct CodeMode {
    pub catalog: SharedCatalog,
    pub limits: Limits,
    /// Pass this to `UpstreamPool::call` so binary results come back as handles.
    pub blobs: Arc<Mutex<BlobStore>>,
    session: SandboxSession,
    discoverer: Option<Discoverer>,
    wait_for: Option<WaitFor>,
}

impl CodeMode {
    /// `dispatcher` receives each call with blob handles expanded to bytes,
    /// and the session's blob store for binary results.
    pub fn new(catalog: SharedCatalog, dispatcher: RawDispatcher, options: CodeModeOptions) -> Self {
        let limits = options.limits.resolve();
        let blobs = Arc::new(Mutex::new(BlobStore::default()));
        let before_call = options.before_call.clone();
        let dispatch_blobs = blobs.clone();
        // beforeCall sees the handles. The dispatcher receives the bytes.
        let dispatch: Dispatcher = Arc::new(move |mut call| {
            let before_call = before_call.clone();
            let blobs = dispatch_blobs.clone();
            let dispatcher = dispatcher.clone();
            Box::pin(async move {
                if let Some(check) = &before_call {
                    check(&call)?;
                }
                let expanded = blobs.lock().unwrap().expand(&Value::Object(call.input))?;
                call.input = match expanded {
                    Value::Object(map) => map,
                    _ => Map::new(),
                };
                dispatcher(call, blobs).await
            })
        });
        let discoverer = options.discover.clone();
        let discover: Option<crate::sandbox::Discover> = discoverer.clone().map(|d| {
            let f: crate::sandbox::Discover = Arc::new(move |query: String| {
                let d = d.clone();
                Box::pin(async move { discover_with(Some(&d), &query).await })
            });
            f
        });
        let clear_blobs = blobs.clone();
        let session = SandboxSession::new(
            catalog.clone(),
            dispatch,
            SessionOptions {
                limits,
                discover,
                install: options.install,
                wait_for: options.wait_for.clone(),
                on_clear: Some(Arc::new(move || clear_blobs.lock().unwrap().clear())),
            },
        );
        CodeMode { catalog, limits, blobs, session, discoverer, wait_for: options.wait_for }
    }

    /// `{ available }` for a non-empty query when a registry is configured, and
    /// `{ available: [], registryError }` when it fails. `None` otherwise.
    pub async fn discover(&self, query: &str) -> Option<Map<String, Value>> {
        discover_with(self.discoverer.as_ref(), query).await
    }

    /// Wait for one server to connect or fail, or for all of them.
    pub async fn wait_for(&self, server: Option<&str>) {
        if let Some(wait_for) = &self.wait_for {
            wait_for(server.map(str::to_string)).await;
        }
    }

    /// Wait for the servers a program names. The sandbox waits for any other
    /// one when the program reaches it. A program that searches every server, or
    /// that names `globalThis` and may list them, waits for all.
    pub async fn wait_for_code(&self, code: &str) {
        if mentions(code, "globalThis") || mentions(code, "codemode.search") {
            return self.wait_for(None).await;
        }
        let named: Vec<String> = {
            let catalog = self.catalog.read().unwrap_or_else(|e| e.into_inner());
            catalog
                .servers
                .iter()
                .filter(|s| s.connecting() && (mentions(code, &s.ident) || mentions(code, &s.name)))
                .map(|s| s.ident.clone())
                .collect()
        };
        for ident in named {
            self.wait_for(Some(&ident)).await;
        }
    }

    pub fn search(&self, query: &str, server: Option<&str>, limit: Option<i64>) -> Result<Map<String, Value>, String> {
        let catalog = self.catalog.read().unwrap_or_else(|e| e.into_inner());
        search_catalog(&catalog, query, SearchOptions { server, limit })
    }

    pub fn describe(&self, target: &str) -> Result<String, String> {
        let catalog = self.catalog.read().unwrap_or_else(|e| e.into_inner());
        describe_target(&catalog, target)
    }

    pub fn sdk(&self) -> String {
        let catalog = self.catalog.read().unwrap_or_else(|e| e.into_inner());
        render_sdk(&catalog)
    }

    /// `reset: true` empties the session (`state`, globals, handles) before running.
    pub async fn execute(&self, code: &str, timeout_ms: Option<u64>, reset: bool) -> ExecuteResult {
        self.session.execute(code, timeout_ms.unwrap_or(self.limits.timeout_ms), reset).await
    }

    pub fn close(&self) {
        self.session.close();
    }
}

/// Whether `word` appears in the code as a whole identifier, comments and strings included.
fn mentions(code: &str, word: &str) -> bool {
    let part = |c: char| c.is_alphanumeric() || c == '_' || c == '$';
    code.match_indices(word).any(|(at, _)| !code[..at].ends_with(part) && !code[at + word.len()..].starts_with(part))
}

async fn discover_with(discoverer: Option<&Discoverer>, query: &str) -> Option<Map<String, Value>> {
    let discoverer = discoverer?;
    if query.trim().is_empty() {
        return None;
    }
    let mut out = Map::new();
    match discoverer(query.to_string()).await {
        Ok(found) => {
            out.insert("available".into(), Value::Array(found));
        }
        Err(error) => {
            out.insert("available".into(), Value::Array(vec![]));
            out.insert("registryError".into(), Value::String(error));
        }
    }
    Some(out)
}
