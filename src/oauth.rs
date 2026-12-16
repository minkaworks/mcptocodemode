//! OAuth for remote MCP servers: `login` signs in through the browser, `serve`
//! uses and refreshes what it saved. One file per server URL, readable only by
//! the user, in the same format the TypeScript releases wrote.

use crate::BoxFuture;
use crate::cache::write_private;
use crate::config::Env;
use crate::error::{Error, Kind, Result};
use crate::mcp::LATEST_PROTOCOL_VERSION;
use crate::mcp::http::Auth;
use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use url::Url;

/// The loopback callback `login` listens on. A registered client is tied to this address.
pub const DEFAULT_CALLBACK_PORT: u16 = 33418;

pub fn callback_url(port: u16) -> String {
    format!("http://127.0.0.1:{port}/callback")
}

/// `$XDG_CONFIG_HOME/mcptocodemode/oauth`, or `~/.config/mcptocodemode/oauth`.
pub fn default_oauth_dir(env: &Env, home: &Path) -> PathBuf {
    let base = match env.get("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        Some(dir) => PathBuf::from(dir),
        None => home.join(".config"),
    };
    base.join("mcptocodemode").join("oauth")
}

/// One file per server URL, so the same server under two names shares a sign-in.
pub fn oauth_file(dir: &Path, server_url: &str) -> PathBuf {
    let digest = Sha256::digest(server_url.as_bytes());
    dir.join(format!("{}.json", &crate::blobs::hex(&digest)[..32]))
}

pub type Opener = Arc<dyn Fn(String) -> BoxFuture<'static, Result<()>> + Send + Sync>;

/// An OAuth client for one MCP server, with its registration and tokens in a file.
pub struct FileOAuthProvider {
    server_name: String,
    server_url: String,
    file: PathBuf,
    redirect_url: String,
    /// Opens the authorization page. Only `login` has one. Without it a server
    /// that needs a sign-in fails with the `login` command, and no client is
    /// registered with its authorization server.
    on_authorize: Option<Opener>,
    verifier: Mutex<Option<String>>,
    expected_state: Arc<Mutex<Option<String>>>,
    resource_metadata_url: Mutex<Option<String>>,
    http: reqwest::Client,
}

enum Outcome {
    Authorized,
    Redirect,
}

#[derive(Debug)]
struct OAuthError {
    code: String,
    message: String,
}

enum Failure {
    OAuth(OAuthError),
    Other(Error),
}

impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        Failure::Other(error)
    }
}

impl Failure {
    fn into_error(self) -> Error {
        match self {
            Failure::OAuth(e) => Error::new(if e.message.is_empty() { e.code } else { e.message }),
            Failure::Other(e) => e,
        }
    }
}

impl FileOAuthProvider {
    pub fn new(server_name: &str, server_url: &str, dir: &Path, redirect_url: Option<String>, on_authorize: Option<Opener>) -> Self {
        FileOAuthProvider {
            server_name: server_name.into(),
            server_url: server_url.into(),
            file: oauth_file(dir, server_url),
            redirect_url: redirect_url.unwrap_or_else(|| callback_url(DEFAULT_CALLBACK_PORT)),
            on_authorize,
            verifier: Mutex::new(None),
            expected_state: Arc::new(Mutex::new(None)),
            resource_metadata_url: Mutex::new(None),
            http: crate::http_client(),
        }
    }

    pub fn file(&self) -> &Path {
        &self.file
    }

    /// The state the last authorization URL carried, for checking the callback.
    pub fn state_cell(&self) -> Arc<Mutex<Option<String>>> {
        self.expected_state.clone()
    }

    fn client_metadata(&self) -> Value {
        json!({
            "client_name": "mcptocodemode",
            "redirect_uris": [self.redirect_url],
            "grant_types": ["authorization_code", "refresh_token"],
            "response_types": ["code"],
            "token_endpoint_auth_method": "none",
        })
    }

    fn read(&self) -> Map<String, Value> {
        std::fs::read_to_string(&self.file)
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .and_then(|value| value.as_object().cloned())
            .unwrap_or_default()
    }

    fn write(&self, mut stored: Map<String, Value>) {
        stored.insert("serverUrl".into(), Value::String(self.server_url.clone()));
        let dir = self.file.parent().map(Path::to_path_buf).unwrap_or_default();
        let _ = write_private(&dir, &self.file, &format!("{}\n", Value::Object(stored)));
    }

    fn client_information(&self) -> Result<Option<Value>> {
        let client = self.read().get("client").cloned().filter(|c| !c.is_null());
        if self.on_authorize.is_none() {
            // Without a person, use the saved registration as it is and never register a new one.
            return match client {
                Some(client) => Ok(Some(client)),
                None => Err(Error::needs_login(&self.server_name)),
            };
        }
        // A registration for another callback address cannot finish this sign-in.
        if let Some(Value::Array(uris)) = client.as_ref().and_then(|c| c.get("redirect_uris"))
            && !uris.iter().any(|u| u.as_str() == Some(self.redirect_url.as_str()))
        {
            return Ok(None);
        }
        Ok(client)
    }

    fn save(&self, key: &str, value: Option<Value>) {
        let mut stored = self.read();
        match value {
            Some(value) => {
                stored.insert(key.into(), value);
            }
            None => {
                stored.shift_remove(key);
            }
        }
        self.write(stored);
    }

    pub fn tokens(&self) -> Option<Value> {
        self.read().get("tokens").cloned().filter(|t| !t.is_null())
    }

    /// Forget this server's registration and tokens.
    pub fn clear(&self) {
        let _ = std::fs::remove_file(&self.file);
    }

    /// Finish a sign-in with the code from the callback.
    pub async fn finish(&self, code: &str) -> Result<()> {
        let metadata = self.resource_metadata_url.lock().unwrap().clone();
        match self.auth(metadata, Some(code.to_string())).await? {
            Outcome::Authorized => Ok(()),
            Outcome::Redirect => Err(Error::with_kind("Unauthorized", Kind::Unauthorized)),
        }
    }

    async fn auth(&self, resource_metadata_url: Option<String>, code: Option<String>) -> Result<Outcome> {
        match self.auth_once(resource_metadata_url.clone(), code.clone()).await {
            Ok(outcome) => Ok(outcome),
            Err(Failure::OAuth(error)) if error.code == "invalid_client" || error.code == "unauthorized_client" => {
                self.write(Map::new());
                self.auth_once(resource_metadata_url, code).await.map_err(Failure::into_error)
            }
            Err(Failure::OAuth(error)) if error.code == "invalid_grant" => {
                self.save("tokens", None);
                self.auth_once(resource_metadata_url, code).await.map_err(Failure::into_error)
            }
            Err(failure) => Err(failure.into_error()),
        }
    }

    async fn get_json(&self, url: &str) -> std::result::Result<Option<(u16, Option<Value>)>, Error> {
        let response =
            self.http.get(url).header("MCP-Protocol-Version", LATEST_PROTOCOL_VERSION).header("accept", "application/json").send().await;
        let Ok(response) = response else { return Ok(None) };
        let status = response.status().as_u16();
        let body = if response.status().is_success() { response.json::<Value>().await.ok() } else { None };
        Ok(Some((status, body)))
    }

    async fn protected_resource_metadata(&self, explicit: Option<&str>) -> Option<Value> {
        let issuer = Url::parse(&self.server_url).ok()?;
        let mut url = match explicit {
            Some(explicit) => Url::parse(explicit).ok()?,
            None => {
                let path = issuer.path().trim_end_matches('/');
                let mut url = issuer.join(&format!("/.well-known/oauth-protected-resource{path}")).ok()?;
                url.set_query(issuer.query());
                url
            }
        };
        let mut response = self.get_json(url.as_str()).await.ok()?;
        let fallback = explicit.is_none()
            && issuer.path() != "/"
            && match &response {
                None => true,
                Some((status, _)) => (400..500).contains(status),
            };
        if fallback {
            url = issuer.join("/.well-known/oauth-protected-resource").ok()?;
            response = self.get_json(url.as_str()).await.ok()?;
        }
        match response {
            Some((status, Some(body))) if (200..300).contains(&status) => Some(body),
            _ => None,
        }
    }

    async fn authorization_server_metadata(&self, server: &Url) -> std::result::Result<Option<Value>, Error> {
        let origin = server.origin().ascii_serialization();
        let urls: Vec<(String, &str)> = if server.path() == "/" {
            vec![
                (format!("{origin}/.well-known/oauth-authorization-server"), "OAuth"),
                (format!("{origin}/.well-known/openid-configuration"), "OpenID provider"),
            ]
        } else {
            let path = server.path().trim_end_matches('/');
            vec![
                (format!("{origin}/.well-known/oauth-authorization-server{path}"), "OAuth"),
                (format!("{origin}/.well-known/openid-configuration{path}"), "OpenID provider"),
                (format!("{origin}{path}/.well-known/openid-configuration"), "OpenID provider"),
            ]
        };
        for (url, kind) in urls {
            match self.get_json(&url).await? {
                None => continue,
                Some((status, body)) => {
                    if (200..300).contains(&status) {
                        return Ok(body);
                    }
                    if (400..500).contains(&status) {
                        continue;
                    }
                    return Err(Error::new(format!("HTTP {status} trying to load {kind} metadata from {url}")));
                }
            }
        }
        Ok(None)
    }

    fn select_resource(&self, metadata: Option<&Value>) -> Result<Option<String>> {
        let Some(metadata) = metadata else { return Ok(None) };
        let Some(configured) = metadata.get("resource").and_then(Value::as_str) else { return Ok(None) };
        let mut requested = Url::parse(&self.server_url).map_err(|_| Error::new("Invalid URL"))?;
        requested.set_fragment(None);
        let configured_url = Url::parse(configured).map_err(|_| Error::new(format!("Invalid resource {configured}")))?;
        let allowed = requested.origin() == configured_url.origin() && {
            let want = with_slash(requested.path());
            let have = with_slash(configured_url.path());
            want.starts_with(&have)
        };
        if !allowed {
            return Err(Error::new(format!("Protected resource {configured} does not match expected {requested} (or origin)")));
        }
        Ok(Some(configured_url.to_string()))
    }

    async fn auth_once(&self, resource_metadata_url: Option<String>, code: Option<String>) -> std::result::Result<Outcome, Failure> {
        if resource_metadata_url.is_some() {
            *self.resource_metadata_url.lock().unwrap() = resource_metadata_url.clone();
        }
        let server_url = Url::parse(&self.server_url).map_err(|_| Error::new("Invalid URL"))?;
        let resource_metadata = self.protected_resource_metadata(resource_metadata_url.as_deref()).await;
        let authorization_server = resource_metadata
            .as_ref()
            .and_then(|m| m.get("authorization_servers"))
            .and_then(Value::as_array)
            .and_then(|list| list.first())
            .and_then(Value::as_str)
            .and_then(|s| Url::parse(s).ok())
            .unwrap_or_else(|| server_url.join("/").unwrap_or(server_url.clone()));
        let resource = self.select_resource(resource_metadata.as_ref())?;
        let metadata = self.authorization_server_metadata(&authorization_server).await?;

        let client = match self.client_information()? {
            Some(client) => client,
            None => {
                if code.is_some() {
                    return Err(Error::new("Existing OAuth client information is required when exchanging an authorization code").into());
                }
                let client = self.register(&authorization_server, metadata.as_ref()).await?;
                self.save("client", Some(client.clone()));
                client
            }
        };

        if let Some(code) = code {
            let verifier = self.verifier.lock().unwrap().clone().ok_or_else(|| Error::new("No sign-in is in progress"))?;
            let mut params = vec![
                ("grant_type".to_string(), "authorization_code".to_string()),
                ("code".to_string(), code),
                ("code_verifier".to_string(), verifier),
                ("redirect_uri".to_string(), self.redirect_url.clone()),
            ];
            if let Some(resource) = &resource {
                params.push(("resource".into(), resource.clone()));
            }
            let tokens = self.token_request(&authorization_server, metadata.as_ref(), &client, params).await?;
            self.save("tokens", Some(tokens));
            return Ok(Outcome::Authorized);
        }

        if let Some(refresh) = self.tokens().and_then(|t| t.get("refresh_token").and_then(Value::as_str).map(str::to_string)) {
            let mut params = vec![("grant_type".to_string(), "refresh_token".to_string()), ("refresh_token".to_string(), refresh.clone())];
            if let Some(resource) = &resource {
                params.push(("resource".into(), resource.clone()));
            }
            match self.token_request(&authorization_server, metadata.as_ref(), &client, params).await {
                Ok(tokens) => {
                    let mut merged = Map::new();
                    merged.insert("refresh_token".into(), Value::String(refresh));
                    if let Some(fresh) = tokens.as_object() {
                        for (k, v) in fresh {
                            merged.insert(k.clone(), v.clone());
                        }
                    }
                    self.save("tokens", Some(Value::Object(merged)));
                    return Ok(Outcome::Authorized);
                }
                // A refused refresh falls through to a new sign-in. Anything else stops here.
                Err(Failure::OAuth(error)) if error.code != "server_error" => {}
                Err(failure) => return Err(failure),
            }
        }

        let state = crate::blobs::random_hex(16);
        *self.expected_state.lock().unwrap() = Some(state.clone());
        let scope = resource_metadata
            .as_ref()
            .and_then(|m| m.get("scopes_supported"))
            .and_then(Value::as_array)
            .map(|list| list.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(" "))
            .filter(|s| !s.is_empty());
        let authorization_url = self.authorization_url(&authorization_server, metadata.as_ref(), &client, &state, scope, resource)?;
        let Some(open) = &self.on_authorize else {
            return Err(Error::needs_login(&self.server_name).into());
        };
        open(authorization_url).await?;
        Ok(Outcome::Redirect)
    }

    async fn register(&self, server: &Url, metadata: Option<&Value>) -> std::result::Result<Value, Failure> {
        let url = match metadata {
            Some(metadata) => match metadata.get("registration_endpoint").and_then(Value::as_str) {
                Some(endpoint) => endpoint.to_string(),
                None => return Err(Error::new("Incompatible auth server: does not support dynamic client registration").into()),
            },
            None => server.join("/register").map_err(|e| Error::new(e.to_string()))?.to_string(),
        };
        let response = self
            .http
            .post(&url)
            .header("content-type", "application/json")
            .body(self.client_metadata().to_string())
            .send()
            .await
            .map_err(|e| Error::new(e.to_string()))?;
        if !response.status().is_success() {
            return Err(oauth_failure(response).await);
        }
        response.json::<Value>().await.map_err(|e| Error::new(e.to_string()).into())
    }

    async fn token_request(
        &self,
        server: &Url,
        metadata: Option<&Value>,
        client: &Value,
        mut params: Vec<(String, String)>,
    ) -> std::result::Result<Value, Failure> {
        let url = match metadata.and_then(|m| m.get("token_endpoint")).and_then(Value::as_str) {
            Some(endpoint) => endpoint.to_string(),
            None => server.join("/token").map_err(|e| Error::new(e.to_string()))?.to_string(),
        };
        let supported: Vec<String> = metadata
            .and_then(|m| m.get("token_endpoint_auth_methods_supported"))
            .and_then(Value::as_array)
            .map(|list| list.iter().filter_map(Value::as_str).map(str::to_string).collect())
            .unwrap_or_default();
        let client_id = client.get("client_id").and_then(Value::as_str).unwrap_or_default().to_string();
        let secret = client.get("client_secret").and_then(Value::as_str).map(str::to_string);
        let method = select_auth_method(client, secret.is_some(), &supported);
        let mut request = self.http.post(&url).header("accept", "application/json");
        match method {
            "client_secret_basic" => {
                let credentials = STANDARD.encode(format!("{client_id}:{}", secret.clone().unwrap_or_default()));
                request = request.header("authorization", format!("Basic {credentials}"));
            }
            "client_secret_post" => {
                params.push(("client_id".into(), client_id));
                if let Some(secret) = secret {
                    params.push(("client_secret".into(), secret));
                }
            }
            _ => params.push(("client_id".into(), client_id)),
        }
        let body = url::form_urlencoded::Serializer::new(String::new()).extend_pairs(params.iter()).finish();
        let response = request
            .header("content-type", "application/x-www-form-urlencoded")
            .body(body)
            .send()
            .await
            .map_err(|e| Error::new(e.to_string()))?;
        if !response.status().is_success() {
            return Err(oauth_failure(response).await);
        }
        let tokens: Value = response.json().await.map_err(|e| Error::new(e.to_string()))?;
        if tokens.get("access_token").and_then(Value::as_str).is_none() {
            return Err(Error::new("Invalid token response").into());
        }
        Ok(tokens)
    }

    fn authorization_url(
        &self,
        server: &Url,
        metadata: Option<&Value>,
        client: &Value,
        state: &str,
        scope: Option<String>,
        resource: Option<String>,
    ) -> Result<String> {
        let mut url = match metadata {
            Some(metadata) => {
                let endpoint = metadata.get("authorization_endpoint").and_then(Value::as_str).unwrap_or_default();
                let types = metadata.get("response_types_supported").and_then(Value::as_array);
                if !types.is_some_and(|t| t.iter().any(|v| v.as_str() == Some("code"))) {
                    return Err(Error::new("Incompatible auth server: does not support response type code"));
                }
                if let Some(methods) = metadata.get("code_challenge_methods_supported").and_then(Value::as_array)
                    && !methods.iter().any(|v| v.as_str() == Some("S256"))
                {
                    return Err(Error::new("Incompatible auth server: does not support code challenge method S256"));
                }
                Url::parse(endpoint).map_err(|_| Error::new("Invalid authorization endpoint"))?
            }
            None => server.join("/authorize").map_err(|e| Error::new(e.to_string()))?,
        };
        let mut raw = [0u8; 32];
        getrandom::fill(&mut raw).map_err(|e| Error::new(e.to_string()))?;
        let verifier = URL_SAFE_NO_PAD.encode(raw);
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        *self.verifier.lock().unwrap() = Some(verifier);
        {
            let mut query = url.query_pairs_mut();
            query
                .append_pair("response_type", "code")
                .append_pair("client_id", client.get("client_id").and_then(Value::as_str).unwrap_or_default())
                .append_pair("code_challenge", &challenge)
                .append_pair("code_challenge_method", "S256")
                .append_pair("redirect_uri", &self.redirect_url)
                .append_pair("state", state);
            if let Some(scope) = &scope {
                query.append_pair("scope", scope);
                if scope.contains("offline_access") {
                    query.append_pair("prompt", "consent");
                }
            }
            if let Some(resource) = &resource {
                query.append_pair("resource", resource);
            }
        }
        Ok(url.to_string())
    }
}

fn with_slash(path: &str) -> String {
    if path.ends_with('/') { path.to_string() } else { format!("{path}/") }
}

fn select_auth_method(client: &Value, has_secret: bool, supported: &[String]) -> &'static str {
    const METHODS: [&str; 3] = ["client_secret_basic", "client_secret_post", "none"];
    if supported.is_empty() {
        return if has_secret { "client_secret_post" } else { "none" };
    }
    if let Some(declared) = client.get("token_endpoint_auth_method").and_then(Value::as_str)
        && let Some(method) = METHODS.iter().find(|m| **m == declared)
        && supported.iter().any(|s| s == method)
    {
        return method;
    }
    if has_secret && supported.iter().any(|s| s == "client_secret_basic") {
        return "client_secret_basic";
    }
    if has_secret && supported.iter().any(|s| s == "client_secret_post") {
        return "client_secret_post";
    }
    if supported.iter().any(|s| s == "none") {
        return "none";
    }
    if has_secret { "client_secret_post" } else { "none" }
}

async fn oauth_failure(response: reqwest::Response) -> Failure {
    let status = response.status().as_u16();
    let text = response.text().await.unwrap_or_default();
    match serde_json::from_str::<Value>(&text) {
        Ok(body) if body.get("error").and_then(Value::as_str).is_some() => {
            let code = body["error"].as_str().unwrap_or_default().to_string();
            let message = body.get("error_description").and_then(Value::as_str).unwrap_or(&code).to_string();
            Failure::OAuth(OAuthError { code, message })
        }
        _ => Failure::Other(Error::new(format!("HTTP {status}: Invalid OAuth error response. Raw body: {text}"))),
    }
}

impl Auth for FileOAuthProvider {
    fn bearer(&self) -> Option<String> {
        self.tokens().and_then(|t| t.get("access_token").and_then(Value::as_str).map(str::to_string))
    }

    fn unauthorized(&self, resource_metadata: Option<String>) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move {
            match self.auth(resource_metadata, None).await? {
                Outcome::Authorized => Ok(()),
                Outcome::Redirect => Err(Error::with_kind("Unauthorized", Kind::Unauthorized)),
            }
        })
    }
}

/// The loopback server `login` waits on for the browser's redirect.
pub struct CallbackServer {
    code: tokio::sync::oneshot::Receiver<Result<String>>,
    task: tokio::task::JoinHandle<()>,
}

impl CallbackServer {
    pub async fn bind(port: u16, expected_state: Arc<Mutex<Option<String>>>) -> Result<Self> {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", port)).await.map_err(|error| {
            if error.kind() == std::io::ErrorKind::AddrInUse {
                Error::new(format!("Port {port} is in use. Pass --port with a free one."))
            } else {
                Error::new(format!("Could not listen on port {port}: {error}"))
            }
        })?;
        let (tx, rx) = tokio::sync::oneshot::channel();
        let task = tokio::spawn(async move {
            let mut tx = Some(tx);
            while let Ok((stream, _)) = listener.accept().await {
                let expected = expected_state.lock().unwrap().clone();
                if let Some(result) = answer_callback(stream, port, expected).await
                    && let Some(sender) = tx.take()
                {
                    let _ = sender.send(result);
                    break;
                }
            }
        });
        Ok(CallbackServer { code: rx, task })
    }

    /// The authorization code, or why there is none.
    pub async fn code(&mut self, timeout: Duration) -> Result<String> {
        match tokio::time::timeout(timeout, &mut self.code).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(Error::new("The callback server stopped")),
            Err(_) => Err(Error::new(format!("No sign-in within {} s", timeout.as_secs()))),
        }
    }
}

impl Drop for CallbackServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn answer_callback(stream: tokio::net::TcpStream, port: u16, expected: Option<String>) -> Option<Result<String>> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut stream = stream;
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 4096];
    while !buffer.windows(4).any(|w| w == b"\r\n\r\n") && buffer.len() < 65_536 {
        let n = stream.read(&mut chunk).await.ok()?;
        if n == 0 {
            break;
        }
        buffer.extend_from_slice(&chunk[..n]);
    }
    let head = String::from_utf8_lossy(&buffer);
    let target = head.lines().next()?.split_whitespace().nth(1)?.to_string();
    let url = Url::parse(&format!("http://127.0.0.1:{port}{target}")).ok()?;
    if url.path() != "/callback" {
        let _ = stream.write_all(b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n").await;
        return None;
    }
    let param = |name: &str| url.query_pairs().find(|(k, _)| k == name).map(|(_, v)| v.into_owned());
    let error = param("error");
    let code = param("code");
    let state = param("state");
    let ok = error.is_none() && code.is_some() && (expected.is_none() || state == expected);
    let body = if ok {
        "<!doctype html><title>Signed in</title><p>Signed in to the MCP server. You can close this tab.</p>"
    } else {
        "<!doctype html><title>Sign-in failed</title><p>Sign-in did not complete. Return to the terminal.</p>"
    };
    let status = if ok { "200 OK" } else { "400 Bad Request" };
    let response = format!(
        "HTTP/1.1 {status}\r\ncontent-type: text/html; charset=utf-8\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(response.as_bytes()).await;
    let _ = stream.shutdown().await;
    Some(if let Some(error) = error {
        let detail = param("error_description").map(|d| format!(" ({d})")).unwrap_or_default();
        Err(Error::new(format!("The authorization server refused: {error}{detail}")))
    } else if code.is_none() {
        Err(Error::new("The callback had no authorization code"))
    } else if !ok {
        Err(Error::new("The callback state did not match this sign-in"))
    } else {
        Ok(code.unwrap_or_default())
    })
}

/// Open a URL in the default browser. The caller also prints it, in case nothing opens.
pub fn open_browser(url: &str) {
    let mut command = if cfg!(target_os = "macos") {
        let mut c = std::process::Command::new("open");
        c.arg(url);
        c
    } else if cfg!(windows) {
        let mut c = std::process::Command::new("cmd");
        c.args(["/c", "start", "", url]);
        c
    } else {
        let mut c = std::process::Command::new("xdg-open");
        c.arg(url);
        c
    };
    let _ = command.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn();
}
