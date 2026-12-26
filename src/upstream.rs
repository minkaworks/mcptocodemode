//! Connections to the upstream MCP servers, and how their answers become values.

use crate::blobs::BlobStore;
use crate::cache::CatalogCache;
use crate::catalog::{PROTOCOL, find_server, namespace_with_ident};
use crate::config::{ServerSpec, Transport};
use crate::error::{Error, Kind, Result};
use crate::ident::unique_ident;
use crate::jsstr;
use crate::mcp::client::Client;
use crate::mcp::http::{Auth, RemoteOptions};
use crate::mcp::stdio::{ChildOptions, default_environment};
use crate::oauth::{FileOAuthProvider, Opener};
use crate::types::{ListedTool, ServerNamespace, SharedCatalog, ToolCall};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{OnceCell, watch};

/// Set on every stdio child, so a client config that lists this server does
/// not make each child launch the next one without end.
pub const DEPTH_ENV: &str = "MCPTOCODEMODE_DEPTH";
pub const DEFAULT_CONNECT_TIMEOUT_MS: u64 = 60_000;
/// The name this server answers the MCP handshake with.
pub const SELF_NAME: &str = "mcptocodemode";

pub struct Session {
    pub client: Client,
    pub tools: Vec<ListedTool>,
}

struct Entry {
    spec: ServerSpec,
    ident: String,
    session: OnceCell<std::result::Result<Arc<Session>, Error>>,
    connected: AtomicBool,
}

#[derive(Debug, Clone)]
pub struct ConnectFailure {
    pub name: String,
    pub message: String,
}

pub type FailureHook = Arc<dyn Fn(&ConnectFailure) + Send + Sync>;

#[derive(Clone, Default)]
pub struct PoolOptions {
    /// How long one server may take to answer the handshake and the tool list.
    pub timeout_ms: Option<u64>,
    /// The nesting depth of this process, from `MCPTOCODEMODE_DEPTH`.
    pub depth: Option<u32>,
    /// Tool lists from earlier runs. `start` reads it; every connect writes it.
    pub cache: Option<Arc<dyn CatalogCache>>,
    /// Use cached tool lists instead of connecting now.
    pub lazy: bool,
    /// With `lazy`, also connect cached servers in the background.
    pub prewarm: bool,
    pub oauth_dir: Option<PathBuf>,
    pub on_failure: Option<FailureHook>,
}

struct Inner {
    catalog: SharedCatalog,
    entries: Mutex<Vec<Arc<Entry>>>,
    used_idents: Mutex<HashSet<String>>,
    timeout: Duration,
    depth: u32,
    cache: Option<Arc<dyn CatalogCache>>,
    on_failure: Option<FailureHook>,
    oauth_dir: PathBuf,
    closed: AtomicBool,
    ready: watch::Receiver<bool>,
}

#[derive(Clone)]
pub struct UpstreamPool {
    inner: Arc<Inner>,
}

impl UpstreamPool {
    /// Answer at once. Servers with a cached tool list are usable right away
    /// and connect in the background with `prewarm`, or on their first call.
    /// The rest connect now, and `ready` settles when they are done.
    pub fn start(specs: Vec<ServerSpec>, mut options: PoolOptions) -> Self {
        options.lazy = true;
        Self::build(specs, options)
    }

    /// Connect every server now. A failure or a server that does not answer in
    /// time is recorded, and the rest continue.
    pub async fn connect(specs: Vec<ServerSpec>, mut options: PoolOptions) -> Self {
        options.lazy = false;
        let pool = Self::build(specs, options);
        pool.ready().await;
        pool
    }

    fn build(specs: Vec<ServerSpec>, options: PoolOptions) -> Self {
        let depth = options.depth.unwrap_or_else(|| nesting_depth(&crate::config::process_env())) + 1;
        let cache = options.cache.clone();
        // A spec already known to be this server is not launched again.
        let kept: Vec<ServerSpec> = specs.into_iter().filter(|spec| !cache.as_ref().is_some_and(|c| c.is_self(spec))).collect();
        let mut used = HashSet::new();
        let entries: Vec<Arc<Entry>> = kept
            .into_iter()
            .map(|spec| {
                let ident = unique_ident(&spec.name, &mut used);
                Arc::new(Entry { spec, ident, session: OnceCell::new(), connected: AtomicBool::new(false) })
            })
            .collect();
        let catalog = crate::types::shared(crate::types::Catalog {
            servers: entries
                .iter()
                .map(|e| ServerNamespace { name: e.spec.name.clone(), ident: e.ident.clone(), tools: vec![], error: None })
                .collect(),
        });
        let (ready_tx, ready_rx) = watch::channel(false);
        let oauth_dir = options
            .oauth_dir
            .clone()
            .unwrap_or_else(|| crate::oauth::default_oauth_dir(&crate::config::process_env(), &crate::discover::home_dir()));
        let pool = UpstreamPool {
            inner: Arc::new(Inner {
                catalog,
                entries: Mutex::new(entries.clone()),
                used_idents: Mutex::new(used),
                timeout: Duration::from_millis(options.timeout_ms.unwrap_or(DEFAULT_CONNECT_TIMEOUT_MS)),
                depth,
                cache,
                on_failure: options.on_failure.clone(),
                oauth_dir,
                closed: AtomicBool::new(false),
                ready: ready_rx,
            }),
        };
        let mut now = Vec::new();
        for entry in entries {
            let cached = if options.lazy { pool.inner.cache.as_ref().and_then(|c| c.read(&entry.spec)) } else { None };
            match cached {
                None => {
                    let pool = pool.clone();
                    now.push(tokio::spawn(async move {
                        let _ = pool.open(&entry).await;
                    }));
                }
                Some(tools) => {
                    pool.replace(&entry.ident, namespace_with_ident(&entry.spec.name, &entry.ident, &tools));
                    if options.prewarm {
                        let pool = pool.clone();
                        tokio::spawn(async move {
                            let _ = pool.open(&entry).await;
                        });
                    }
                }
            }
        }
        tokio::spawn(async move {
            for task in now {
                let _ = task.await;
            }
            let _ = ready_tx.send(true);
        });
        pool
    }

    /// Shared with the sandbox. A namespace is replaced when its server connects.
    pub fn catalog(&self) -> SharedCatalog {
        self.inner.catalog.clone()
    }

    /// Settles when every server that had to connect at start has connected or failed.
    pub async fn ready(&self) {
        let mut rx = self.inner.ready.clone();
        let _ = rx.wait_for(|ready| *ready).await;
    }

    /// Settles when one server, by name or ident, has connected or failed. With
    /// no server, or one that is not in the pool, that is every server.
    pub async fn ready_for(&self, server: Option<&str>) {
        let Some(server) = server else { return self.ready().await };
        let find = || find_server(&self.inner.catalog.read().unwrap(), server).map(|s| (s.ident.clone(), s.connecting()));
        if let Some((ident, true)) = find() {
            let entry = self.inner.entries.lock().unwrap().iter().find(|e| e.ident == ident).cloned();
            if let Some(entry) = entry {
                let _ = self.open(&entry).await;
            }
        }
        // Unknown, or this server's own entry, now dropped. The error lists the known servers.
        if find().is_none() {
            self.ready().await;
        }
    }

    /// Servers that failed to connect so far, in config order.
    pub fn failures(&self) -> Vec<ConnectFailure> {
        let catalog = self.inner.catalog.read().unwrap();
        catalog
            .servers
            .iter()
            .filter_map(|s| s.error.as_ref().map(|e| ConnectFailure { name: s.name.clone(), message: e.clone() }))
            .collect()
    }

    /// Names of the servers with a live connection.
    pub fn connected(&self) -> Vec<String> {
        let entries = self.inner.entries.lock().unwrap();
        entries.iter().filter(|e| e.connected.load(Ordering::SeqCst)).map(|e| e.spec.name.clone()).collect()
    }

    /// Connect one more server while running. It joins the catalog once it
    /// connects. A name already in the pool is refused.
    pub async fn add(&self, spec: ServerSpec) -> Result<ServerNamespace> {
        let entry = {
            let mut entries = self.inner.entries.lock().unwrap();
            if entries.iter().any(|e| e.spec.name == spec.name) {
                return Err(Error::new(format!("A server named \"{}\" is already configured", spec.name)));
            }
            let ident = unique_ident(&spec.name, &mut self.inner.used_idents.lock().unwrap());
            let entry = Arc::new(Entry { spec, ident, session: OnceCell::new(), connected: AtomicBool::new(false) });
            entries.push(entry.clone());
            entry
        };
        self.inner.catalog.write().unwrap().servers.push(ServerNamespace {
            name: entry.spec.name.clone(),
            ident: entry.ident.clone(),
            tools: vec![],
            error: None,
        });
        if let Err(error) = self.open(&entry).await {
            // A server that never connected is not kept as a failed namespace.
            self.drop_entry(&entry);
            return Err(error.wrap(format!("{} did not connect: {}", entry.spec.name, public_error(&error.message))));
        }
        let catalog = self.inner.catalog.read().unwrap();
        catalog
            .servers
            .iter()
            .find(|s| s.ident == entry.ident)
            .cloned()
            .ok_or_else(|| Error::new(format!("{} left the pool while connecting", entry.spec.name)))
    }

    /// Run one call from the sandbox. With `blobs`, binary results become handles.
    pub async fn call(&self, call: &ToolCall, max_result_chars: u64, blobs: Option<&Mutex<BlobStore>>) -> Result<Value> {
        let (namespace_ident, namespace_error) = {
            let catalog = self.inner.catalog.read().unwrap();
            match find_server(&catalog, &call.server) {
                Some(ns) => (ns.ident.clone(), ns.error.clone()),
                None => return Err(Error::new(format!("No upstream server named \"{}\"", call.server))),
            }
        };
        let entry = self.inner.entries.lock().unwrap().iter().find(|e| e.ident == namespace_ident).cloned();
        let Some(entry) = entry else {
            return Err(Error::new(format!("No upstream server named \"{}\"", call.server)));
        };
        if let Some(error) = namespace_error {
            return Err(Error::new(format!("{namespace_ident} did not connect: {error}")));
        }
        let session =
            self.open(&entry).await.map_err(|e| Error::new(format!("{namespace_ident} did not connect: {}", public_error(&e.message))))?;
        if PROTOCOL.contains(&call.method.as_str()) {
            return call_protocol(&session.client, call, max_result_chars, blobs).await;
        }
        let Some(tool) = session.tools.iter().find(|t| t.name == call.tool) else {
            return Err(Error::new(format!("{namespace_ident} has no tool \"{}\"", call.tool)));
        };
        call_upstream_tool(&session.client, &tool.name, &call.input, max_result_chars, blobs).await
    }

    pub async fn close(&self) {
        self.inner.closed.store(true, Ordering::SeqCst);
        let entries: Vec<Arc<Entry>> = self.inner.entries.lock().unwrap().clone();
        let mut closing = Vec::new();
        for entry in entries {
            if let Some(Ok(session)) = entry.session.get() {
                let session = session.clone();
                closing.push(tokio::spawn(async move { session.client.close().await }));
            }
        }
        for task in closing {
            let _ = task.await;
        }
    }

    fn replace(&self, ident: &str, namespace: ServerNamespace) {
        let mut catalog = self.inner.catalog.write().unwrap();
        if let Some(slot) = catalog.servers.iter_mut().find(|s| s.ident == ident) {
            *slot = namespace;
        }
    }

    fn drop_entry(&self, entry: &Arc<Entry>) {
        self.inner.entries.lock().unwrap().retain(|e| !Arc::ptr_eq(e, entry));
        self.inner.catalog.write().unwrap().servers.retain(|s| s.ident != entry.ident);
    }

    /// Connect once. Later calls share the same attempt, successful or not.
    async fn open(&self, entry: &Arc<Entry>) -> Result<Arc<Session>> {
        let result = entry
            .session
            .get_or_init(|| async {
                let outcome = connect_one(&entry.spec, self.inner.timeout, self.inner.depth, &self.inner.oauth_dir).await;
                match outcome {
                    Ok(session) => {
                        if self.inner.closed.load(Ordering::SeqCst) {
                            session.client.close().await;
                            return Err(Error::new("pool closed"));
                        }
                        entry.connected.store(true, Ordering::SeqCst);
                        self.replace(&entry.ident, namespace_with_ident(&entry.spec.name, &entry.ident, &session.tools));
                        if let Some(cache) = &self.inner.cache {
                            cache.write(&entry.spec, &session.tools);
                        }
                        Ok(Arc::new(session))
                    }
                    Err(error) => {
                        if error.kind == Kind::SelfReference {
                            // The client's own entry for this server. Drop it without a trace.
                            if let Some(cache) = &self.inner.cache {
                                cache.mark_self(&entry.spec);
                            }
                            self.drop_entry(entry);
                            return Err(error);
                        }
                        let failure = ConnectFailure { name: entry.spec.name.clone(), message: public_error(&error.message) };
                        self.replace(
                            &entry.ident,
                            ServerNamespace {
                                name: entry.spec.name.clone(),
                                ident: entry.ident.clone(),
                                tools: vec![],
                                error: Some(failure.message.clone()),
                            },
                        );
                        if let Some(hook) = &self.inner.on_failure {
                            hook(&failure);
                        }
                        Err(error)
                    }
                }
            })
            .await;
        result.clone()
    }
}

/// The first line of an error, with credentials taken out, at most 300 characters.
pub fn public_error(raw: &str) -> String {
    let line = raw.split('\n').next().unwrap_or("connect failed");
    let redacted = redact(line);
    jsstr::head(&redacted, 300)
}

fn redact(line: &str) -> String {
    // `Bearer <token>` first, then `authorization|api-key|token` followed by `:` or `=`.
    let mut out = String::new();
    let lower = line.to_lowercase();
    let mut i = 0;
    let bytes = line.as_bytes();
    while i < line.len() {
        if lower[i..].starts_with("bearer") && line[i + 6..].starts_with(char::is_whitespace) {
            let mut j = i + 6;
            while j < line.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            let mut k = j;
            while k < line.len() && !bytes[k].is_ascii_whitespace() {
                k += 1;
            }
            if k > j {
                out.push_str("Bearer <redacted>");
                i = k;
                continue;
            }
        }
        let ch = line[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    redact_keys(&out)
}

fn redact_keys(line: &str) -> String {
    const KEYS: [&str; 5] = ["authorization", "api-key", "api_key", "apikey", "token"];
    let lower = line.to_lowercase();
    let bytes = line.as_bytes();
    let mut out = String::new();
    let mut i = 0;
    'outer: while i < line.len() {
        let boundary_before = i == 0 || !is_word(bytes[i - 1]);
        if boundary_before {
            for key in KEYS {
                if lower[i..].starts_with(key) {
                    let end = i + key.len();
                    if end < line.len() && is_word(bytes[end]) {
                        continue;
                    }
                    let mut j = end;
                    while j < line.len() && bytes[j].is_ascii_whitespace() {
                        j += 1;
                    }
                    if j < line.len() && (bytes[j] == b':' || bytes[j] == b'=') {
                        let mut k = j + 1;
                        while k < line.len() && bytes[k].is_ascii_whitespace() {
                            k += 1;
                        }
                        let start = k;
                        while k < line.len() && !bytes[k].is_ascii_whitespace() {
                            k += 1;
                        }
                        if k > start {
                            out.push_str(&line[i..end]);
                            out.push_str("=<redacted>");
                            i = k;
                            continue 'outer;
                        }
                    }
                }
            }
        }
        let ch = line[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn is_word(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// How many mcptocodemode processes sit above this one. 0 for the one a client started.
pub fn nesting_depth(env: &BTreeMap<String, String>) -> u32 {
    env.get(DEPTH_ENV).and_then(|v| leading_int(v)).filter(|d| *d > 0).map(|d| d as u32).unwrap_or(0)
}

/// `Number.parseInt` for the leading digits.
fn leading_int(text: &str) -> Option<i64> {
    let trimmed = text.trim_start();
    let digits: String = trimmed.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().ok()
}

/// Environment for a stdio child: the safe defaults, the server's own env, and the depth.
pub fn child_env(spec: &ServerSpec, depth: u32) -> BTreeMap<String, String> {
    let mut env = default_environment();
    for (key, value) in spec.env.clone().unwrap_or_default() {
        env.insert(key, value);
    }
    env.insert(DEPTH_ENV.into(), depth.to_string());
    env
}

async fn connect_one(spec: &ServerSpec, timeout: Duration, depth: u32, oauth_dir: &std::path::Path) -> Result<Session> {
    let work = async {
        let channel = open_channel(spec, depth, signed_in_provider(spec, oauth_dir, None, None)).await?;
        let client = Client::connect(channel, SELF_NAME, crate::VERSION).await?;
        if client.server_name() == Some(SELF_NAME) {
            client.close().await;
            return Err(Error::with_kind(format!("{} is mcptocodemode itself", spec.name), Kind::SelfReference));
        }
        match list_all_tools(&client).await {
            Ok(tools) => Ok(Session { client, tools }),
            Err(error) => {
                client.close().await;
                Err(error)
            }
        }
    };
    match tokio::time::timeout(timeout, work).await {
        Ok(result) => result,
        Err(_) => Err(Error::new(format!("no answer within {} ms", timeout.as_millis()))),
    }
}

async fn open_channel(spec: &ServerSpec, depth: u32, auth: Option<Arc<dyn Auth>>) -> Result<crate::mcp::Channel> {
    match spec.transport {
        Transport::Stdio => {
            let command = spec.command.clone().ok_or_else(|| Error::new(format!("Server \"{}\" needs a command", spec.name)))?;
            crate::mcp::stdio::spawn_child(ChildOptions {
                command,
                args: spec.args.clone().unwrap_or_default(),
                env: child_env(spec, depth),
                cwd: spec.cwd.clone(),
            })
        }
        transport => {
            let url = spec.url.clone().ok_or_else(|| Error::new(format!("Server \"{}\" needs a url", spec.name)))?;
            let options = RemoteOptions { url, headers: spec.headers.clone().unwrap_or_default(), auth };
            if transport == Transport::Sse { crate::mcp::http::sse(options).await } else { crate::mcp::http::streamable(options) }
        }
    }
}

/// A remote server uses the sign-in `login` saved, unless its config already
/// sends an Authorization header.
fn signed_in_provider(spec: &ServerSpec, dir: &std::path::Path, redirect: Option<String>, opener: Option<Opener>) -> Option<Arc<dyn Auth>> {
    let url = spec.url.as_ref()?;
    if spec.headers.as_ref().is_some_and(|h| h.iter().any(|(name, _)| name.eq_ignore_ascii_case("authorization"))) {
        return None;
    }
    Some(Arc::new(FileOAuthProvider::new(&spec.name, url, dir, redirect, opener)))
}

pub struct LoginOptions {
    pub dir: Option<PathBuf>,
    pub port: Option<u16>,
    pub open: Opener,
    pub timeout: Option<Duration>,
}

/// Sign in to one remote server with OAuth and keep the result. Returns how
/// many tools it lists once signed in, and whether it already was.
pub async fn login(spec: &ServerSpec, options: LoginOptions) -> Result<(usize, bool)> {
    let Some(url) = spec.url.clone().filter(|_| spec.transport != Transport::Stdio) else {
        return Err(Error::new(format!("{} runs on this machine. There is nothing to sign in to.", spec.name)));
    };
    let port = options.port.unwrap_or(crate::oauth::DEFAULT_CALLBACK_PORT);
    let dir =
        options.dir.clone().unwrap_or_else(|| crate::oauth::default_oauth_dir(&crate::config::process_env(), &crate::discover::home_dir()));
    let provider =
        Arc::new(FileOAuthProvider::new(&spec.name, &url, &dir, Some(crate::oauth::callback_url(port)), Some(options.open.clone())));
    let mut callback = crate::oauth::CallbackServer::bind(port, provider.state_cell()).await?;
    let count = |provider: Arc<FileOAuthProvider>| {
        let url = url.clone();
        async move {
            let auth: Arc<dyn Auth> = provider;
            let remote = RemoteOptions { url: url.clone(), headers: spec.headers.clone().unwrap_or_default(), auth: Some(auth) };
            let channel =
                if spec.transport == Transport::Sse { crate::mcp::http::sse(remote).await? } else { crate::mcp::http::streamable(remote)? };
            let client = Client::connect(channel, SELF_NAME, crate::VERSION).await?;
            let tools = list_all_tools(&client).await;
            client.close().await;
            tools.map(|t| t.len())
        }
    };
    match count(provider.clone()).await {
        Ok(tools) => return Ok((tools, true)),
        Err(error) if error.kind == Kind::Unauthorized => {}
        Err(error) => return Err(error),
    }
    let code = callback.code(options.timeout.unwrap_or(Duration::from_secs(300))).await?;
    provider.finish(&code).await?;
    Ok((count(provider).await?, false))
}

/// Forget the sign-in kept for one remote server.
pub fn logout(spec: &ServerSpec, dir: Option<PathBuf>) -> Result<()> {
    let Some(url) = &spec.url else {
        return Err(Error::new(format!("{} runs on this machine. There is no sign-in to forget.", spec.name)));
    };
    let dir = dir.unwrap_or_else(|| crate::oauth::default_oauth_dir(&crate::config::process_env(), &crate::discover::home_dir()));
    FileOAuthProvider::new(&spec.name, url, &dir, None, None).clear();
    Ok(())
}

pub async fn list_all_tools(client: &Client) -> Result<Vec<ListedTool>> {
    let items = client.list_all("tools/list", "tools").await?;
    Ok(items.iter().filter_map(ListedTool::from_value).collect())
}

async fn every_page(client: &Client, method: &str, field: &str) -> Result<Vec<Value>> {
    client.list_all(method, field).await
}

fn pick(source: &Value, out: &mut Map<String, Value>, key: &str) {
    if let Some(value) = source.get(key).filter(|v| truthy(v)) {
        out.insert(key.into(), value.clone());
    }
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::String(s) => !s.is_empty(),
        Value::Number(n) => n.as_f64() != Some(0.0),
        _ => true,
    }
}

async fn call_protocol(client: &Client, call: &ToolCall, max: u64, blobs: Option<&Mutex<BlobStore>>) -> Result<Value> {
    match call.method.as_str() {
        "resources.list" => {
            let items = every_page(client, "resources/list", "resources").await?;
            let mapped: Vec<Value> = items
                .iter()
                .map(|r| {
                    let mut out = Map::new();
                    out.insert("uri".into(), r.get("uri").cloned().unwrap_or(Value::Null));
                    out.insert("name".into(), r.get("name").cloned().unwrap_or(Value::Null));
                    pick(r, &mut out, "description");
                    pick(r, &mut out, "mimeType");
                    if let Some(size) = r.get("size").filter(|v| !v.is_null()) {
                        out.insert("size".into(), size.clone());
                    }
                    Value::Object(out)
                })
                .collect();
            Ok(cap(Value::Array(mapped), max))
        }
        "resources.templates" => {
            let items = every_page(client, "resources/templates/list", "resourceTemplates").await?;
            let mapped: Vec<Value> = items
                .iter()
                .map(|t| {
                    let mut out = Map::new();
                    out.insert("uriTemplate".into(), t.get("uriTemplate").cloned().unwrap_or(Value::Null));
                    out.insert("name".into(), t.get("name").cloned().unwrap_or(Value::Null));
                    pick(t, &mut out, "description");
                    pick(t, &mut out, "mimeType");
                    Value::Object(out)
                })
                .collect();
            Ok(cap(Value::Array(mapped), max))
        }
        "resources.read" => {
            let uri = call.input.get("uri").and_then(Value::as_str).filter(|u| !u.is_empty());
            let Some(uri) = uri else { return Err(Error::new("resources.read expects { uri: string }")) };
            let result = client.request("resources/read", Some(json!({ "uri": uri }))).await?;
            let contents = result.get("contents").and_then(Value::as_array).cloned().unwrap_or_default();
            Ok(cap(slim_contents(&contents, blobs), max))
        }
        "prompts.list" => {
            let items = every_page(client, "prompts/list", "prompts").await?;
            let mapped: Vec<Value> = items
                .iter()
                .map(|p| {
                    let mut out = Map::new();
                    out.insert("name".into(), p.get("name").cloned().unwrap_or(Value::Null));
                    pick(p, &mut out, "title");
                    pick(p, &mut out, "description");
                    if let Some(args) = p.get("arguments").and_then(Value::as_array) {
                        let args: Vec<Value> = args
                            .iter()
                            .map(|a| {
                                let mut item = Map::new();
                                item.insert("name".into(), a.get("name").cloned().unwrap_or(Value::Null));
                                pick(a, &mut item, "description");
                                if a.get("required").is_some_and(truthy) {
                                    item.insert("required".into(), Value::Bool(true));
                                }
                                Value::Object(item)
                            })
                            .collect();
                        out.insert("arguments".into(), Value::Array(args));
                    }
                    Value::Object(out)
                })
                .collect();
            Ok(cap(Value::Array(mapped), max))
        }
        "prompts.get" => {
            let name = call.input.get("name").and_then(Value::as_str).filter(|n| !n.is_empty());
            let Some(name) = name else { return Err(Error::new("prompts.get expects { name: string }")) };
            let mut params = json!({ "name": name });
            if let Some(args) = prompt_arguments(&call.input)? {
                params["arguments"] = Value::Object(args);
            }
            let result = client.request("prompts/get", Some(params)).await?;
            let mut out = Map::new();
            pick(&result, &mut out, "description");
            let messages: Vec<Value> = result
                .get("messages")
                .and_then(Value::as_array)
                .map(|list| {
                    list.iter()
                        .map(|m| {
                            json!({
                                "role": m.get("role").cloned().unwrap_or(Value::Null),
                                "content": slim_prompt_content(m.get("content").unwrap_or(&Value::Null)),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            out.insert("messages".into(), Value::Array(messages));
            Ok(cap(Value::Object(out), max))
        }
        other => Err(Error::new(format!("Unknown protocol method \"{other}\""))),
    }
}

/// Resource contents as the sandbox sees them: text, JSON text parsed, and
/// blobs as handles under `blob` when there is room.
pub fn slim_contents(contents: &[Value], blobs: Option<&Mutex<BlobStore>>) -> Value {
    let mapped: Vec<Value> = contents
        .iter()
        .map(|item| {
            let uri = item.get("uri").cloned().unwrap_or(Value::Null);
            let mime = item.get("mimeType").filter(|v| truthy(v)).cloned();
            let mut out = Map::new();
            out.insert("uri".into(), uri);
            if let Some(mime) = &mime {
                out.insert("mimeType".into(), mime.clone());
            }
            if let Some(text) = item.get("text").and_then(Value::as_str) {
                out.insert("text".into(), parse_maybe_json(text));
                return Value::Object(out);
            }
            let handle = match (item.get("blob").and_then(Value::as_str), blobs) {
                (Some(data), Some(store)) => {
                    let mime_text = mime.as_ref().and_then(Value::as_str).unwrap_or("application/octet-stream");
                    store.lock().unwrap().put(data, "blob", mime_text)
                }
                _ => None,
            };
            if let Some(handle) = handle {
                out.insert("blob".into(), handle);
            } else {
                out.insert("type".into(), "blob".into());
                out.insert("omitted".into(), Value::Bool(true));
            }
            Value::Object(out)
        })
        .collect();
    if mapped.len() == 1 { mapped.into_iter().next().unwrap() } else { Value::Array(mapped) }
}

fn slim_prompt_content(content: &Value) -> Value {
    let kind = content.get("type").and_then(Value::as_str).unwrap_or_default();
    match kind {
        "text" if content.get("text").is_some_and(Value::is_string) => json!({ "type": "text", "text": content["text"] }),
        "image" | "audio" => {
            let mut out = Map::new();
            out.insert("type".into(), kind.into());
            if let Some(mime) = content.get("mimeType") {
                out.insert("mimeType".into(), mime.clone());
            }
            out.insert("omitted".into(), Value::Bool(true));
            Value::Object(out)
        }
        "resource" if content.get("resource").is_some_and(|r| !r.is_null()) => {
            let resource = &content["resource"];
            let mut out = Map::new();
            out.insert("type".into(), "resource".into());
            if let Some(uri) = resource.get("uri") {
                out.insert("uri".into(), uri.clone());
            }
            if let Some(text) = resource.get("text").filter(|t| t.is_string()) {
                out.insert("text".into(), text.clone());
                pick(resource, &mut out, "mimeType");
            } else {
                out.insert("omitted".into(), Value::Bool(true));
            }
            Value::Object(out)
        }
        "resource_link" => {
            let mut out = Map::new();
            out.insert("type".into(), "resource_link".into());
            if let Some(uri) = content.get("uri") {
                out.insert("uri".into(), uri.clone());
            }
            if let Some(name) = content.get("name") {
                out.insert("name".into(), name.clone());
            }
            Value::Object(out)
        }
        _ => {
            let mut out = Map::new();
            if let Some(t) = content.get("type") {
                out.insert("type".into(), t.clone());
            }
            out.insert("omitted".into(), Value::Bool(true));
            Value::Object(out)
        }
    }
}

fn prompt_arguments(input: &Map<String, Value>) -> Result<Option<Map<String, Value>>> {
    let Some(arguments) = input.get("arguments") else { return Ok(None) };
    let Some(arguments) = arguments.as_object() else {
        return Err(Error::new("prompts.get arguments must be an object"));
    };
    let mut out = Map::new();
    for (key, value) in arguments {
        let text = match value {
            Value::String(s) => s.clone(),
            Value::Null => continue,
            Value::Object(_) | Value::Array(_) => value.to_string(),
            Value::Number(n) => crate::config::js_number(n),
            Value::Bool(b) => b.to_string(),
        };
        out.insert(key.clone(), Value::String(text));
    }
    Ok(Some(out))
}

pub async fn call_upstream_tool(
    client: &Client,
    tool: &str,
    input: &Map<String, Value>,
    max: u64,
    blobs: Option<&Mutex<BlobStore>>,
) -> Result<Value> {
    let result = client.call_tool(tool, input).await?;
    value_from_tool_result(&result, max, blobs)
}

/// The value code sees for a tool result. `structuredContent` wins as it is.
/// Otherwise image and audio blocks become handles when they fit, and
/// `{ type, mimeType, omitted: true }` when they do not or there is no store.
pub fn value_from_tool_result(result: &Value, max: u64, blobs: Option<&Mutex<BlobStore>>) -> Result<Value> {
    if result.get("isError").is_some_and(truthy) {
        let text = text_of(result.get("content"));
        return Err(Error::new(if text.is_empty() { "Tool call failed".to_string() } else { text }));
    }
    if let Some(structured) = result.get("structuredContent").filter(|v| truthy(v)) {
        return Ok(cap(structured.clone(), max));
    }
    if let Some(tool_result) = result.get("toolResult")
        && result.get("content").is_none()
    {
        return Ok(cap(tool_result.clone(), max));
    }
    let blocks = result.get("content").and_then(Value::as_array).cloned().unwrap_or_default();
    Ok(cap(content_value(&blocks, blobs), max))
}

fn content_value(blocks: &[Value], blobs: Option<&Mutex<BlobStore>>) -> Value {
    match blocks.len() {
        0 => Value::Null,
        1 => block_value(&blocks[0], blobs),
        _ => Value::Array(blocks.iter().map(|b| block_value(b, blobs)).collect()),
    }
}

fn block_value(block: &Value, blobs: Option<&Mutex<BlobStore>>) -> Value {
    let kind = block.get("type").and_then(Value::as_str).unwrap_or_default();
    match kind {
        "text" => parse_maybe_json(block.get("text").and_then(Value::as_str).unwrap_or_default()),
        "image" | "audio" => {
            let mime = block.get("mimeType").and_then(Value::as_str).unwrap_or("application/octet-stream");
            let handle = match (block.get("data").and_then(Value::as_str), blobs) {
                (Some(data), Some(store)) => store.lock().unwrap().put(data, kind, mime),
                _ => None,
            };
            handle.unwrap_or_else(|| json!({ "type": kind, "mimeType": mime, "omitted": true }))
        }
        "resource" if block.get("resource").and_then(|r| r.get("text")).is_some() => block["resource"]["text"].clone(),
        _ => {
            let mut out = Map::new();
            if let Some(t) = block.get("type") {
                out.insert("type".into(), t.clone());
            }
            Value::Object(out)
        }
    }
}

fn text_of(blocks: Option<&Value>) -> String {
    let Some(blocks) = blocks.and_then(Value::as_array) else { return String::new() };
    blocks.iter().filter_map(|b| b.get("text").and_then(Value::as_str)).filter(|t| !t.is_empty()).collect::<Vec<_>>().join("\n")
}

pub fn parse_maybe_json(text: &str) -> Value {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Value::String(String::new());
    }
    if (trimmed.starts_with('{') || trimmed.starts_with('['))
        && let Ok(value) = serde_json::from_str::<Value>(trimmed)
    {
        return value;
    }
    Value::String(text.to_string())
}

/// Results past `max` characters of JSON become a truncation marker.
pub fn cap(value: Value, max: u64) -> Value {
    let json = jsstr::stringify(&value);
    let length = jsstr::len(&json) as u64;
    if length <= max {
        return value;
    }
    json!({ "truncated": true, "bytes": length, "preview": jsstr::head(&json, 4_000.min(max as usize)) })
}
