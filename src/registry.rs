//! Search and look up servers in an MCP registry, with an optional local index.

use crate::BoxFuture;
use crate::config::{Env, ServerSpec, Transport};
use serde::Deserialize;
use serde_json::value::RawValue;
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::io::{BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The official MCP registry.
pub const DEFAULT_REGISTRY_URL: &str = "https://registry.modelcontextprotocol.io";

/// Bump when the stored index shape changes.
const INDEX_FORMAT: u64 = 1;

#[derive(Debug, Clone, PartialEq)]
pub struct Need {
    pub name: String,
    pub secret: bool,
    pub description: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallKind {
    Npm,
    Pypi,
    Oci,
    Remote,
}

impl InstallKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            InstallKind::Npm => "npm",
            InstallKind::Pypi => "pypi",
            InstallKind::Oci => "oci",
            InstallKind::Remote => "remote",
        }
    }
}

pub type SpecBuilder = Arc<dyn Fn(&str, &Env) -> ServerSpec + Send + Sync>;

/// One way to run a registry server, already turned into what UpstreamPool launches.
#[derive(Clone)]
pub struct InstallOption {
    pub kind: InstallKind,
    /// The command line or URL, shown to a person before anything runs.
    pub display: String,
    /// Environment variables or headers the server needs. Secrets are marked.
    pub needs: Vec<Need>,
    /// Variables passed through only when set, such as a token that replaces an OAuth sign-in.
    pub optional: Vec<String>,
    pub build: SpecBuilder,
}

impl InstallOption {
    pub fn spec(&self, name: &str, env: &Env) -> ServerSpec {
        (self.build)(name, env)
    }
}

impl std::fmt::Debug for InstallOption {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InstallOption").field("kind", &self.kind).field("display", &self.display).finish()
    }
}

/// How much the registry vouches for who published a server. `owner` means the
/// publisher also owns the repository the entry points at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Publisher {
    Owner,
    Namespace,
}

impl Publisher {
    pub fn as_str(&self) -> &'static str {
        match self {
            Publisher::Owner => "owner",
            Publisher::Namespace => "namespace",
        }
    }
}

#[derive(Debug, Clone)]
pub struct RegistryServer {
    pub name: String,
    pub description: String,
    pub version: String,
    pub repository: Option<String>,
    pub publisher: Publisher,
    pub install: Vec<InstallOption>,
}

/// A fetch: GET a URL, answer status and body.
pub type Fetch = Arc<dyn Fn(String) -> BoxFuture<'static, Result<(u16, String), String>> + Send + Sync>;

#[derive(Clone, Default)]
pub struct RegistryOptions {
    pub url: Option<String>,
    /// Per request for lookups and index pages.
    pub timeout_ms: Option<u64>,
    /// For the registry's own search, which is slow on the official registry.
    pub search_timeout_ms: Option<u64>,
    pub fetch: Option<Fetch>,
    /// Where to keep a local index of the registry.
    pub index_file: Option<PathBuf>,
    /// With an index file and no index yet, a search starts building it in the background. Default true.
    pub sync_on_search: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncResult {
    pub servers: usize,
    pub full: bool,
}

#[derive(Default)]
struct IndexState {
    loaded: bool,
    index: Option<Vec<IndexEntry>>,
    stored_since: Option<String>,
    /// A sync finished in this process.
    synced: bool,
}

/// One stored server: what ranking reads, and the rest as JSON text. Parsed
/// values for the whole registry take about a gigabyte.
struct IndexEntry {
    name: Box<str>,
    description: Box<str>,
    repository: Option<Box<str>>,
    /// The text search matches against.
    text: Box<str>,
    json: Box<str>,
}

impl IndexEntry {
    fn new(server: &Value, json: &str) -> Self {
        let name = server.get("name").and_then(Value::as_str).unwrap_or_default();
        let description = server.get("description").and_then(Value::as_str).unwrap_or_default();
        IndexEntry {
            name: name.into(),
            description: description.into(),
            repository: server.pointer("/repository/url").and_then(Value::as_str).map(Into::into),
            text: search_text(name, description).into(),
            json: json.into(),
        }
    }
}

/// The index file. Its servers stay as text until each one is read.
#[derive(Deserialize)]
struct StoredIndex<'a> {
    format: u64,
    url: String,
    #[serde(rename = "syncedAt", default)]
    synced_at: String,
    #[serde(borrow)]
    servers: Vec<&'a RawValue>,
}

struct Inner {
    url: String,
    timeout_ms: u64,
    search_timeout_ms: u64,
    fetch: Fetch,
    index_file: Option<PathBuf>,
    sync_on_search: bool,
    state: tokio::sync::Mutex<IndexState>,
    searches: Mutex<HashMap<String, Vec<RegistryServer>>>,
    /// The sync in flight, shared by everyone who asks for one meanwhile.
    syncing: Mutex<Option<SyncWatch>>,
    refreshed: tokio::sync::OnceCell<()>,
}

type SyncWatch = tokio::sync::watch::Receiver<Option<Result<SyncResult, RegistryError>>>;

#[derive(Clone)]
pub struct RegistryClient {
    inner: Arc<Inner>,
}

#[derive(Debug, Clone)]
pub struct RegistryError {
    pub message: String,
    pub status: Option<u16>,
}

impl std::fmt::Display for RegistryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

fn default_fetch() -> Fetch {
    Arc::new(|url: String| {
        Box::pin(async move {
            let response = crate::http_client()
                .get(&url)
                .header("accept", "application/json")
                .send()
                .await
                .map_err(|e| format!("fetch failed: {e}"))?;
            let status = response.status().as_u16();
            let body = response.text().await.map_err(|e| e.to_string())?;
            Ok((status, body))
        })
    })
}

impl RegistryClient {
    pub fn new(options: RegistryOptions) -> Self {
        let url = options.url.unwrap_or_else(|| DEFAULT_REGISTRY_URL.into());
        let url = url.strip_suffix('/').map(str::to_string).unwrap_or(url);
        let timeout_ms = options.timeout_ms.unwrap_or(15_000);
        RegistryClient {
            inner: Arc::new(Inner {
                url,
                timeout_ms,
                search_timeout_ms: options.search_timeout_ms.unwrap_or(timeout_ms.max(45_000)),
                fetch: options.fetch.unwrap_or_else(default_fetch),
                index_file: options.index_file,
                sync_on_search: options.sync_on_search.unwrap_or(true),
                state: tokio::sync::Mutex::new(IndexState::default()),
                searches: Mutex::new(HashMap::new()),
                syncing: Mutex::new(None),
                refreshed: tokio::sync::OnceCell::new(),
            }),
        }
    }

    /// Latest active versions matching `query`, best fit first.
    pub async fn search(&self, query: &str, limit: usize) -> Result<Vec<RegistryServer>, RegistryError> {
        let key = query.trim().to_lowercase();
        if self.inner.index_file.is_some() {
            self.load().await;
            {
                let state = self.inner.state.lock().await;
                if let Some(index) = &state.index {
                    return Ok(search_index(index, &key, limit));
                }
            }
            // The first sync takes a while. Until it is done, ask the registry, which is slow but complete.
            if self.inner.sync_on_search {
                let me = self.clone();
                tokio::spawn(async move {
                    let _ = me.sync(None).await;
                });
            }
        }
        if let Some(found) = self.inner.searches.lock().unwrap().get(&key) {
            return Ok(found.iter().take(limit).cloned().collect());
        }
        // The registry matches its search text literally inside names, so "time zone" finds nothing.
        // Send the longest word and rank the results here with all of them.
        let mut words = query_words(&key);
        words.sort_by_key(|w| std::cmp::Reverse(w.chars().count()));
        let term = words.first().cloned().unwrap_or_else(|| key.clone());
        let body = self
            .request(&format!("/v0/servers?search={}&version=latest&limit=50", encode_uri_component(&term)), self.inner.search_timeout_ms)
            .await?;
        let ranked = rank(entries(&body), &key);
        // A failed search is not cached, so the next one tries again.
        self.inner.searches.lock().unwrap().insert(key, ranked.clone());
        Ok(ranked.into_iter().take(limit).collect())
    }

    /// Bring the local index up to date: the whole registry the first time,
    /// then only what changed since the last sync. One sync runs at a time:
    /// a sync asked for while another runs gets that one's result.
    pub async fn sync(&self, on_progress: Option<&(dyn Fn(usize) + Send + Sync)>) -> Result<SyncResult, RegistryError> {
        let rx = loop {
            let running = {
                let mut slot = self.inner.syncing.lock().unwrap();
                match slot.as_ref() {
                    Some(running) => running.clone(),
                    None => {
                        let (tx, rx) = tokio::sync::watch::channel(None);
                        *slot = Some(rx.clone());
                        break (tx, rx);
                    }
                }
            };
            let mut waiting = running.clone();
            let outcome = waiting.wait_for(Option::is_some).await.map(|result| result.clone());
            match outcome {
                Ok(result) => return result.expect("waited for a result"),
                // The sync was dropped before it finished; run one here.
                Err(_) => {
                    let mut slot = self.inner.syncing.lock().unwrap();
                    if slot.as_ref().is_some_and(|rx| rx.same_channel(&running)) {
                        *slot = None;
                    }
                }
            }
        };
        let (tx, rx) = rx;
        let result = self.run_sync(on_progress).await;
        {
            let mut slot = self.inner.syncing.lock().unwrap();
            if slot.as_ref().is_some_and(|r| r.same_channel(&rx)) {
                *slot = None;
            }
        }
        let _ = tx.send(Some(result.clone()));
        result
    }

    async fn run_sync(&self, on_progress: Option<&(dyn Fn(usize) + Send + Sync)>) -> Result<SyncResult, RegistryError> {
        let Some(index_file) = self.inner.index_file.clone() else {
            return Err(RegistryError { message: "sync needs indexFile".into(), status: None });
        };
        self.load().await;
        let started_at = crate::cache::iso_now();
        let (full, stored) = {
            let state = self.inner.state.lock().await;
            (state.index.is_none() || state.stored_since.is_none(), state.stored_since.clone())
        };
        // In the order the registry sent them. `None` removes the server.
        let mut changes: Vec<(String, Option<IndexEntry>)> = Vec::new();
        let mut cursor: Option<String> = None;
        let mut seen = 0;
        let mut pages = 0;
        loop {
            let mut params = vec![("version", "latest".to_string()), ("limit", "100".to_string())];
            if !full && let Some(stored) = &stored {
                params.push(("updated_since", stored.clone()));
            }
            if let Some(cursor) = &cursor {
                params.push(("cursor", cursor.clone()));
            }
            let query: Vec<String> = params.iter().map(|(k, v)| format!("{k}={}", form_encode(v))).collect();
            let body = self.request(&format!("/v0/servers?{}", query.join("&")), self.inner.timeout_ms).await?;
            let servers = body.get("servers").and_then(Value::as_array).cloned().unwrap_or_default();
            for entry in &servers {
                let Some(server) = entry.get("server") else { continue };
                let Some(name) = server.get("name").and_then(Value::as_str) else { continue };
                let status = entry
                    .pointer("/_meta/io.modelcontextprotocol.registry~1official/status")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty());
                let entry = status.is_none_or(|s| s == "active").then(|| {
                    let compacted = compact(server);
                    IndexEntry::new(&compacted, &compacted.to_string())
                });
                changes.push((name.to_string(), entry));
            }
            pages += 1;
            seen += servers.len();
            if let Some(progress) = on_progress {
                progress(seen);
            }
            cursor = body.pointer("/metadata/nextCursor").and_then(Value::as_str).map(str::to_string);
            if cursor.is_none() {
                break;
            }
        }
        let mut state = self.inner.state.lock().await;
        let current = if full { Vec::new() } else { state.index.take().unwrap_or_default() };
        let (index, changed) = apply(current, changes);
        let count = index.len();
        // Nothing new to store. After several pages the date is worth saving, so the next sync does not repeat them.
        let written = if full || changed || pages > 1 { write_index(&index_file, &self.inner.url, &started_at, &index) } else { Ok(()) };
        *state = IndexState { loaded: true, index: Some(index), stored_since: Some(started_at), synced: true };
        written.map_err(|e| RegistryError { message: e.to_string(), status: None })?;
        Ok(SyncResult { servers: count, full })
    }

    /// Whether the index file looks like one `sync` wrote for this registry,
    /// from its first and last bytes. Reading it whole is left to the first search.
    pub fn has_index_file(&self) -> bool {
        self.inner.index_file.as_deref().is_some_and(|file| looks_complete(file, &self.inner.url).unwrap_or(false))
    }

    /// Before the first search, fetch what changed since the index was stored,
    /// waiting for it at most `wait`. Later calls do nothing. Without an index
    /// it does nothing either: search builds one.
    pub async fn refresh_once(&self, wait: Duration) {
        self.load().await;
        {
            let state = self.inner.state.lock().await;
            if state.index.is_none() || state.synced {
                return;
            }
        }
        self.inner
            .refreshed
            .get_or_init(|| async {
                let me = self.clone();
                let sync = tokio::spawn(async move {
                    if let Err(error) = me.sync(None).await {
                        eprintln!("mcptocodemode: registry sync failed: {error}");
                    }
                });
                let _ = tokio::time::timeout(wait, sync).await;
            })
            .await;
    }

    /// True once a local index is loaded or built.
    pub async fn has_index(&self) -> bool {
        self.load().await;
        self.inner.state.lock().await.index.is_some()
    }

    async fn load(&self) {
        let mut state = self.inner.state.lock().await;
        if state.loaded {
            return;
        }
        state.loaded = true;
        let Some(file) = &self.inner.index_file else { return };
        // No index yet, or an unreadable one. The next sync rebuilds it.
        let Ok(text) = std::fs::read_to_string(file) else { return };
        let Ok(stored) = serde_json::from_str::<StoredIndex>(&text) else { return };
        if stored.format != INDEX_FORMAT || stored.url != self.inner.url {
            return;
        }
        let entries = stored.servers.iter().filter_map(|raw| {
            let entry = IndexEntry::new(&serde_json::from_str(raw.get()).ok()?, raw.get());
            Some((entry.name.to_string(), Some(entry)))
        });
        state.index = Some(apply(Vec::new(), entries).0);
        state.stored_since = Some(stored.synced_at);
    }

    /// One server by its registry name, latest version.
    pub async fn get(&self, name: &str) -> Result<Option<RegistryServer>, RegistryError> {
        match self.request(&format!("/v0/servers/{}/versions/latest", encode_uri_component(name)), self.inner.timeout_ms).await {
            Ok(body) => Ok(normalize(&body).filter(|entry| entry.name == name)),
            Err(error) if error.status == Some(404) => Ok(None),
            Err(error) => Err(error),
        }
    }

    async fn request(&self, path: &str, timeout_ms: u64) -> Result<Value, RegistryError> {
        let url = format!("{}{}", self.inner.url, path);
        let answer = tokio::time::timeout(Duration::from_millis(timeout_ms), (self.inner.fetch)(url)).await;
        let (status, body) = match answer {
            Err(_) => {
                return Err(RegistryError { message: format!("registry did not answer within {timeout_ms} ms"), status: None });
            }
            Ok(Err(message)) => return Err(RegistryError { message, status: None }),
            Ok(Ok(answer)) => answer,
        };
        if !(200..300).contains(&status) {
            return Err(RegistryError { message: format!("registry answered {status}"), status: Some(status) });
        }
        serde_json::from_str(&body).map_err(|e| RegistryError { message: e.to_string(), status: None })
    }
}

/// Apply changes by name, keeping each server's place, and say whether anything differs.
fn apply(current: Vec<IndexEntry>, changes: impl IntoIterator<Item = (String, Option<IndexEntry>)>) -> (Vec<IndexEntry>, bool) {
    let mut at_name: HashMap<String, usize> = current.iter().enumerate().map(|(at, entry)| (entry.name.to_string(), at)).collect();
    let mut slots: Vec<Option<IndexEntry>> = current.into_iter().map(Some).collect();
    let mut changed = false;
    for (name, entry) in changes {
        match entry {
            None => {
                if let Some(at) = at_name.remove(&name) {
                    slots[at] = None;
                    changed = true;
                }
            }
            Some(entry) => match at_name.get(&name) {
                Some(&at) => {
                    changed |= slots[at].as_ref().is_none_or(|old| old.json != entry.json);
                    slots[at] = Some(entry);
                }
                None => {
                    at_name.insert(name, slots.len());
                    slots.push(Some(entry));
                    changed = true;
                }
            },
        }
    }
    (slots.into_iter().flatten().collect(), changed)
}

/// How the index file starts, up to the date of its sync.
fn index_header(url: &str) -> String {
    format!("{{\"format\":{INDEX_FORMAT},\"url\":{},\"syncedAt\":", Value::from(url))
}

fn looks_complete(file: &Path, url: &str) -> std::io::Result<bool> {
    use std::io::{Seek, SeekFrom};
    let header = index_header(url);
    let mut start = vec![0; header.len()];
    let mut end = [0; 2];
    let mut file = std::fs::File::open(file)?;
    file.read_exact(&mut start)?;
    file.seek(SeekFrom::End(-2))?;
    file.read_exact(&mut end)?;
    Ok(start == header.as_bytes() && &end == b"]}")
}

/// Write the whole index beside its file, then swap it in, so a reader never sees half of one.
fn write_index(file: &Path, url: &str, synced_at: &str, index: &[IndexEntry]) -> std::io::Result<()> {
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let temp = PathBuf::from(format!("{}.{}.tmp", file.display(), std::process::id()));
    let mut out = BufWriter::new(std::fs::File::create(&temp)?);
    write!(out, "{}{},\"servers\":[", index_header(url), Value::from(synced_at))?;
    for (at, entry) in index.iter().enumerate() {
        if at > 0 {
            out.write_all(b",")?;
        }
        out.write_all(entry.json.as_bytes())?;
    }
    out.write_all(b"]}")?;
    // Closes the file too: Windows does not rename an open one.
    out.into_inner().map_err(|e| e.into_error())?;
    std::fs::rename(&temp, file)
}

fn search_index(index: &[IndexEntry], query: &str, limit: usize) -> Vec<RegistryServer> {
    let words = query_words(query);
    if words.is_empty() {
        return vec![];
    }
    let mut scored: Vec<(&IndexEntry, i64)> = index
        .iter()
        .filter(|entry| words.iter().any(|w| entry.text.contains(w.as_str())))
        .map(|entry| (entry, score_of(&entry.name, &entry.description, entry.repository.as_deref(), &words)))
        .collect();
    scored.sort_by_key(|(_, score)| std::cmp::Reverse(*score));
    let mut out = Vec::new();
    for (entry, _) in scored {
        if let Ok(server) = serde_json::from_str::<Value>(&entry.json)
            && let Some(server) = normalize(&json!({ "server": server }))
            && !server.install.is_empty()
        {
            out.push(server);
        }
        if out.len() >= limit {
            break;
        }
    }
    out
}

/// What search shows the model for one installable server.
pub fn available_server(server: &RegistryServer, env: &Env) -> Value {
    let ready = server.install.iter().find(|option| option.needs.iter().all(|need| env.contains_key(&need.name)));
    let option = ready.or(server.install.first());
    let description = if crate::jsstr::len(&server.description) > 160 {
        format!("{}…", crate::jsstr::head(&server.description, 159))
    } else {
        server.description.clone()
    };
    let mut out = Map::new();
    out.insert("name".into(), server.name.clone().into());
    out.insert("description".into(), description.into());
    out.insert("version".into(), server.version.clone().into());
    out.insert("publisher".into(), server.publisher.as_str().into());
    if let Some(repository) = &server.repository {
        out.insert("repository".into(), repository.clone().into());
    }
    out.insert("runs".into(), option.map(|o| o.display.clone()).unwrap_or_default().into());
    out.insert("kind".into(), option.map(|o| o.kind.as_str()).unwrap_or("remote").into());
    out.insert(
        "needs".into(),
        Value::Array(option.map(|o| o.needs.iter().map(|n| Value::String(n.name.clone())).collect()).unwrap_or_default()),
    );
    out.insert("ready".into(), ready.is_some().into());
    Value::Object(out)
}

/// The fields an index keeps from each registry entry.
fn compact(server: &Value) -> Value {
    let mut out = Map::new();
    out.insert("name".into(), server.get("name").cloned().unwrap_or(Value::Null));
    for key in ["description", "version"] {
        if let Some(value) = server.get(key).filter(|v| truthy(v)) {
            out.insert(key.into(), value.clone());
        }
    }
    if let Some(url) = server.pointer("/repository/url").filter(|v| truthy(v)) {
        out.insert("repository".into(), json!({ "url": url }));
    }
    for key in ["packages", "remotes"] {
        if let Some(list) = server.get(key).and_then(Value::as_array).filter(|l| !l.is_empty()) {
            out.insert(key.into(), Value::Array(list.clone()));
        }
    }
    Value::Object(out)
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::String(s) => !s.is_empty(),
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        _ => true,
    }
}

fn entries(body: &Value) -> Vec<RegistryServer> {
    let list = body.get("servers").and_then(Value::as_array).cloned().unwrap_or_default();
    let mut out: Vec<RegistryServer> = Vec::new();
    for entry in &list {
        let status = entry.pointer("/_meta/io.modelcontextprotocol.registry~1official/status").and_then(Value::as_str);
        if status.is_some_and(|s| !s.is_empty() && s != "active") {
            continue;
        }
        if let Some(server) = normalize(entry)
            && !server.install.is_empty()
            && !out.iter().any(|s| s.name == server.name)
        {
            out.push(server);
        }
    }
    out
}

/// True when the publisher is the brand a query names: com.supabase or io.github.supabase for "supabase".
pub fn is_vendor(name: &str, query: &str) -> bool {
    let namespace = name.split('/').next().unwrap_or_default().to_lowercase();
    let label = publisher_label(&namespace);
    query_words(&query.to_lowercase()).contains(&label)
}

fn query_words(query: &str) -> Vec<String> {
    query.split(|c: char| !(c.is_ascii_lowercase() || c.is_ascii_digit())).filter(|w| w.chars().count() > 1).map(str::to_string).collect()
}

/// The publisher label: `github` for io.github.github, `stripe` for com.stripe.
fn publisher_label(namespace: &str) -> String {
    if let Some(github) = namespace.strip_prefix("io.github.")
        && !github.is_empty()
    {
        return github.to_string();
    }
    namespace.split('.').nth(1).unwrap_or(namespace).to_string()
}

fn split_name(name: &str) -> (String, String) {
    let mut parts = name.split('/');
    let namespace = parts.next().unwrap_or_default().to_string();
    let short = parts.next().unwrap_or_default().to_string();
    (namespace, short)
}

/// Lowercase short name, publisher, and description, for matching.
fn search_text(name: &str, description: &str) -> String {
    let (namespace, short) = split_name(&name.to_lowercase());
    format!("{short} {} {}", publisher_label(&namespace), description.to_lowercase())
}

fn strip_mcp_affixes(short: &str) -> String {
    // short.replace(/(^mcp-(server-)?)|(-mcp(-server)?$)/g, "")
    let mut s = short;
    if let Some(rest) = s.strip_prefix("mcp-") {
        s = rest.strip_prefix("server-").unwrap_or(rest);
    }
    let s = if let Some(rest) = s.strip_suffix("-mcp-server") {
        rest
    } else if let Some(rest) = s.strip_suffix("-mcp") {
        rest
    } else {
        s
    };
    s.to_string()
}

/// How well a server fits the query.
fn score_of(name: &str, description: &str, repository: Option<&str>, words: &[String]) -> i64 {
    let (namespace, short) = split_name(&name.to_lowercase());
    let label = publisher_label(&namespace);
    let text = description.to_lowercase();
    let mut total = if publisher_of(name, repository) == Publisher::Owner { 2 } else { 0 };
    let stripped = strip_mcp_affixes(&short);
    for word in words {
        // The namespace is verified against that GitHub account or domain, so this is the vendor.
        if label == *word {
            total += 12;
        } else if label.contains(word.as_str()) {
            total += 2;
        }
        if stripped == *word {
            total += 8;
        } else if short.contains(word.as_str()) {
            total += 4;
        }
        if text.contains(word.as_str()) {
            total += 1;
        }
    }
    total
}

fn rank(servers: Vec<RegistryServer>, query: &str) -> Vec<RegistryServer> {
    let words = query_words(query);
    let mut scored: Vec<(RegistryServer, i64)> = servers
        .into_iter()
        .map(|s| {
            let score = score_of(&s.name, &s.description, s.repository.as_deref(), &words);
            (s, score)
        })
        .collect();
    scored.sort_by_key(|(_, score)| std::cmp::Reverse(*score));
    scored.into_iter().map(|(s, _)| s).collect()
}

fn normalize(entry: &Value) -> Option<RegistryServer> {
    let server = entry.get("server")?;
    let name = server.get("name").and_then(Value::as_str).filter(|n| !n.is_empty())?.to_string();
    let version = server.get("version").and_then(Value::as_str).unwrap_or("latest").to_string();
    let repository = server.pointer("/repository/url").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string);
    let mut install = Vec::new();
    for pkg in server.get("packages").and_then(Value::as_array).into_iter().flatten() {
        if let Some(option) = package_option(pkg, &version) {
            install.push(option);
        }
    }
    for remote in server.get("remotes").and_then(Value::as_array).into_iter().flatten() {
        if let Some(option) = remote_option(remote) {
            install.push(option);
        }
    }
    Some(RegistryServer {
        description: server.get("description").and_then(Value::as_str).unwrap_or_default().trim().to_string(),
        version,
        publisher: publisher_of(&name, repository.as_deref()),
        repository,
        install,
        name,
    })
}

fn publisher_of(name: &str, repository: Option<&str>) -> Publisher {
    let namespace = name.split('/').next().unwrap_or_default();
    let lower = namespace.to_lowercase();
    // /^io\.github\.([^.]+)$/i
    let github = lower
        .strip_prefix("io.github.")
        .filter(|rest| !rest.is_empty() && !rest.contains('.'))
        .map(|_| namespace["io.github.".len()..].to_string());
    let repo_owner = repository.and_then(|repo| {
        let lower = repo.to_lowercase();
        let at = lower.find("github.com/")?;
        let rest = &repo[at + "github.com/".len()..];
        let end = rest.find('/')?;
        (end > 0).then(|| rest[..end].to_string())
    });
    if let (Some(github), Some(owner)) = (&github, &repo_owner)
        && github.to_lowercase() == owner.to_lowercase()
    {
        return Publisher::Owner;
    }
    // A reverse-DNS namespace (com.acme) is verified against that domain.
    if github.is_none()
        && let Some(owner) = &repo_owner
        && namespace.split('.').any(|part| part == owner.to_lowercase())
    {
        return Publisher::Owner;
    }
    Publisher::Namespace
}

fn needs_of(vars: Option<&Value>) -> Vec<Need> {
    vars.and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|item| item.get("isRequired").and_then(Value::as_bool) == Some(true) || truthy_field(item, "isRequired"))
        .filter_map(|item| {
            Some(Need {
                name: item.get("name")?.as_str()?.to_string(),
                secret: item.get("isSecret").and_then(Value::as_bool) == Some(true),
                description: item.get("description").and_then(Value::as_str).filter(|d| !d.is_empty()).map(str::to_string),
            })
        })
        .collect()
}

fn truthy_field(item: &Value, key: &str) -> bool {
    item.get(key).is_some_and(truthy)
}

#[derive(Debug, Clone)]
struct RenderedArg {
    args: Vec<String>,
    env: Option<String>,
    required: bool,
}

fn template_variables(value: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = value;
    while let Some(open) = rest.find('{') {
        let after = &rest[open + 1..];
        match after.find('}') {
            Some(close) if close > 0 => {
                out.push(after[..close].to_string());
                rest = &after[close + 1..];
            }
            Some(close) => rest = &after[close + 1..],
            None => break,
        }
    }
    out
}

/// `NAME={var}` with a valid variable name.
fn passthrough_name(value: &str) -> Option<String> {
    let (name, rest) = value.split_once('=')?;
    let mut chars = name.chars();
    let first = chars.next()?;
    if !(first.is_ascii_alphabetic() || first == '_') || !chars.all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return None;
    }
    let inner = rest.strip_prefix('{')?.strip_suffix('}')?;
    if inner.is_empty() || inner.contains('}') {
        return None;
    }
    Some(name.to_string())
}

/// Turn registry arguments into argv parts. `None` when an argument needs
/// input mcptocodemode cannot supply.
fn render_args(args: Option<&Value>) -> Option<Vec<RenderedArg>> {
    let mut out = Vec::new();
    for arg in args.and_then(Value::as_array).into_iter().flatten() {
        let value = arg.get("value").and_then(Value::as_str).or_else(|| arg.get("default").and_then(Value::as_str));
        let kind = arg.get("type").and_then(Value::as_str);
        let name = arg.get("name").and_then(Value::as_str);
        let variables = value.map(template_variables).unwrap_or_default();
        if !variables.is_empty() {
            let passthrough = if kind == Some("named") && name == Some("-e") { value.and_then(passthrough_name) } else { None };
            let required = arg.get("isRequired").and_then(Value::as_bool) == Some(true)
                || variables.iter().any(|v| {
                    arg.get("variables").and_then(|vars| vars.get(v)).and_then(|v| v.get("isRequired")).and_then(Value::as_bool)
                        == Some(true)
                });
            if let Some(env) = passthrough {
                out.push(RenderedArg { args: vec!["-e".into(), env.clone()], env: Some(env), required });
            } else if required {
                return None;
            }
            continue;
        }
        if kind == Some("named") && name.is_some_and(|n| !n.is_empty()) {
            let mut parts = vec![name.unwrap().to_string()];
            if let Some(value) = value {
                parts.push(value.to_string());
            }
            out.push(RenderedArg { args: parts, env: None, required: true });
        } else if let Some(value) = value {
            out.push(RenderedArg { args: vec![value.to_string()], env: None, required: true });
        } else if truthy_field(arg, "isRequired") {
            return None;
        }
    }
    Some(out)
}

/// The argv for this environment: optional passthroughs only when their variable is set.
fn argv_for(parts: &[RenderedArg], env: &Env) -> Vec<String> {
    parts
        .iter()
        .flat_map(|part| match &part.env {
            Some(name) if !part.required && !env.contains_key(name) => vec![],
            _ => part.args.clone(),
        })
        .collect()
}

/// How the argv reads to a person: optional passthroughs in brackets.
fn display_of(parts: &[RenderedArg]) -> Vec<String> {
    parts
        .iter()
        .map(|part| if part.env.is_some() && !part.required { format!("[{}]", part.args.join(" ")) } else { part.args.join(" ") })
        .collect()
}

fn package_option(pkg: &Value, server_version: &str) -> Option<InstallOption> {
    let identifier = pkg.get("identifier").and_then(Value::as_str).filter(|s| !s.is_empty())?.to_string();
    if let Some(transport) = pkg.pointer("/transport/type").and_then(Value::as_str)
        && !transport.is_empty()
        && transport != "stdio"
    {
        return None;
    }
    let runtime = render_args(pkg.get("runtimeArguments"))?;
    let package_args = render_args(pkg.get("packageArguments"))?;
    let version = pkg.get("version").and_then(Value::as_str).unwrap_or(server_version).to_string();
    let declared = needs_of(pkg.get("environmentVariables"));
    let passthrough: Vec<RenderedArg> = runtime.iter().chain(package_args.iter()).filter(|p| p.env.is_some()).cloned().collect();
    let mut needs = declared.clone();
    for part in &passthrough {
        let env = part.env.clone().unwrap_or_default();
        if part.required && !declared.iter().any(|need| need.name == env) {
            needs.push(Need { name: env, secret: true, description: None });
        }
    }
    let optional: Vec<String> = passthrough.iter().filter(|p| !p.required).filter_map(|p| p.env.clone()).collect();
    let names: Vec<String> = needs.iter().map(|n| n.name.clone()).chain(optional.iter().cloned()).collect();

    let make = |kind: InstallKind, command: &str, parts: Vec<RenderedArg>, tail: Vec<RenderedArg>, shown: Vec<String>| {
        let command_owned = command.to_string();
        let names = names.clone();
        let build: SpecBuilder = Arc::new(move |name: &str, env: &Env| {
            let mut args = argv_for(&parts, env);
            args.extend(argv_for(&tail, env));
            let mut spec = ServerSpec::stdio(name, &command_owned, &[]);
            spec.args = Some(args);
            spec.env = Some(names.iter().filter_map(|n| env.get(n).map(|v| (n.clone(), v.clone()))).collect::<Vec<(String, String)>>());
            spec
        });
        InstallOption {
            kind,
            display: std::iter::once(command.to_string()).chain(shown).collect::<Vec<_>>().join(" "),
            needs: needs.clone(),
            optional: optional.clone(),
            build,
        }
    };
    let fixed = |args: &[&str]| RenderedArg { args: args.iter().map(|s| s.to_string()).collect(), env: None, required: true };

    match pkg.get("registryType").and_then(Value::as_str) {
        Some("npm") => {
            let target = format!("{identifier}@{version}");
            let mut parts = runtime.clone();
            parts.push(fixed(&["-y", &target]));
            let mut shown = display_of(&runtime);
            shown.push("-y".into());
            shown.push(target.clone());
            shown.extend(display_of(&package_args));
            Some(make(InstallKind::Npm, "npx", parts, package_args.clone(), shown))
        }
        Some("pypi") => {
            let target = format!("{identifier}=={version}");
            let mut parts = runtime.clone();
            parts.push(fixed(&[&target]));
            let mut shown = display_of(&runtime);
            shown.push(target.clone());
            shown.extend(display_of(&package_args));
            Some(make(InstallKind::Pypi, "uvx", parts, package_args.clone(), shown))
        }
        Some("oci") => {
            let image = if identifier.contains(':') { identifier.clone() } else { format!("{identifier}:{version}") };
            let bare = match image.rfind(':') {
                Some(at) if !image[at + 1..].contains('/') && at + 1 < image.len() => image[..at].to_string(),
                _ => image.clone(),
            };
            // Declared variables pass through by name, so their values never appear on a command line.
            let declared_env: Vec<RenderedArg> = declared
                .iter()
                .filter(|need| !passthrough.iter().any(|p| p.env.as_deref() == Some(need.name.as_str())))
                .map(|need| RenderedArg { args: vec!["-e".into(), need.name.clone()], env: Some(need.name.clone()), required: true })
                .collect();
            // Some entries spell out the whole docker command, image included. Use it, with the image pinned.
            let complete = runtime.first().and_then(|p| p.args.first()).is_some_and(|a| a == "run");
            let with_image: Vec<RenderedArg> = if complete {
                let pinned: Vec<RenderedArg> = runtime
                    .iter()
                    .map(|p| {
                        if p.args.len() == 1 && p.args[0] == bare {
                            RenderedArg { args: vec![image.clone()], ..p.clone() }
                        } else {
                            p.clone()
                        }
                    })
                    .collect();
                let named: std::collections::HashSet<String> = pinned.iter().flat_map(|p| p.args.iter().cloned()).collect();
                // Docker options go before the image. Anything after it is the container's own argv.
                let missing: Vec<RenderedArg> =
                    declared_env.iter().filter(|p| !named.contains(p.env.as_deref().unwrap_or_default())).cloned().collect();
                match pinned.iter().position(|p| p.args.contains(&image)) {
                    None => {
                        let mut out = pinned.clone();
                        out.extend(missing);
                        out.push(fixed(&[&image]));
                        out
                    }
                    Some(at) => {
                        let mut out = pinned[..at].to_vec();
                        out.extend(missing);
                        out.extend(pinned[at..].iter().cloned());
                        out
                    }
                }
            } else {
                let mut out = vec![fixed(&["run", "-i", "--rm"])];
                out.extend(runtime.iter().cloned());
                out.extend(declared_env);
                out.push(fixed(&[&image]));
                out
            };
            let mut shown = display_of(&with_image);
            shown.extend(display_of(&package_args));
            Some(make(InstallKind::Oci, "docker", with_image, package_args.clone(), shown))
        }
        _ => None,
    }
}

fn remote_option(remote: &Value) -> Option<InstallOption> {
    let url = remote.get("url").and_then(Value::as_str).filter(|u| !u.is_empty())?.to_string();
    let transport = match remote.get("type").and_then(Value::as_str) {
        Some("sse") => Transport::Sse,
        Some("streamable-http") | None | Some("") => Transport::Http,
        _ => return None,
    };
    let headers: Vec<Value> = remote.get("headers").and_then(Value::as_array).cloned().unwrap_or_default();
    let needs = headers
        .iter()
        .filter(|h| truthy_field(h, "isRequired") && h.get("value").is_none())
        .filter_map(|h| {
            Some(Need {
                name: h.get("name")?.as_str()?.to_string(),
                secret: h.get("isSecret").and_then(Value::as_bool) == Some(true),
                description: None,
            })
        })
        .collect();
    let build_url = url.clone();
    let build: SpecBuilder = Arc::new(move |name: &str, env: &Env| {
        let mut spec = ServerSpec::remote(name, transport, &build_url);
        let pairs: Vec<(String, String)> = headers
            .iter()
            .filter_map(|h| {
                let header = h.get("name")?.as_str()?.to_string();
                let value = h.get("value").and_then(Value::as_str).map(str::to_string).or_else(|| env.get(&header).cloned())?;
                Some((header, value))
            })
            .collect();
        if !pairs.is_empty() {
            spec.headers = Some(pairs);
        }
        spec
    });
    Some(InstallOption { kind: InstallKind::Remote, display: url, needs, optional: vec![], build })
}

/// `encodeURIComponent`.
pub fn encode_uri_component(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        let c = byte as char;
        if c.is_ascii_alphanumeric() || "-_.!~*'()".contains(c) {
            out.push(c);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// `application/x-www-form-urlencoded`, as `URLSearchParams` writes it.
fn form_encode(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        let c = byte as char;
        if c.is_ascii_alphanumeric() || "*-._".contains(c) {
            out.push(c);
        } else if c == ' ' {
            out.push('+');
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}
