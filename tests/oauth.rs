//! Port of oauth.test.ts. The upstream is a small OAuth-protected MCP server
//! on tiny_http: protected resource metadata, authorization server metadata,
//! dynamic client registration, an authorize endpoint that approves at once,
//! a token endpoint, and `/mcp` with one tool, `whoami`.

mod common;

use mcptocodemode::config::{ServerSpec, Transport};
use mcptocodemode::error::{Error, Kind};
use mcptocodemode::install::{InstallContext, install_server};
use mcptocodemode::oauth::Opener;
use mcptocodemode::registry::{InstallKind, InstallOption, Publisher, RegistryServer};
use mcptocodemode::upstream::{LoginOptions, PoolOptions, UpstreamPool, login, logout};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use tiny_http::{Header, Response, Server};

struct OAuthServer {
    url: String,
    clients: Arc<AtomicUsize>,
    server: Arc<Server>,
}

impl Drop for OAuthServer {
    fn drop(&mut self) {
        self.server.unblock();
    }
}

fn header(name: &str, value: &str) -> Header {
    Header::from_bytes(name.as_bytes(), value.as_bytes()).unwrap()
}

fn json_response(status: u16, body: Value) -> Response<std::io::Cursor<Vec<u8>>> {
    Response::from_string(body.to_string()).with_status_code(status).with_header(header("content-type", "application/json"))
}

fn form(body: &str) -> HashMap<String, String> {
    url::form_urlencoded::parse(body.as_bytes()).into_owned().collect()
}

fn start_oauth_server() -> OAuthServer {
    let server = Arc::new(Server::http("127.0.0.1:0").unwrap());
    let port = server.server_addr().to_ip().unwrap().port();
    let base = format!("http://localhost:{port}");
    let clients = Arc::new(AtomicUsize::new(0));
    // access token -> client id
    let tokens: Arc<Mutex<HashMap<String, String>>> = Arc::default();
    let codes: Arc<Mutex<HashMap<String, String>>> = Arc::default();
    let (serving, counter) = (server.clone(), clients.clone());
    let root = base.clone();
    std::thread::spawn(move || {
        for mut request in serving.incoming_requests() {
            let url = request.url().to_string();
            let path = url.split('?').next().unwrap_or_default().to_string();
            let query: HashMap<String, String> = url.split_once('?').map(|(_, q)| form(q)).unwrap_or_default();
            let mut body = String::new();
            let _ = request.as_reader().read_to_string(&mut body);
            let method = request.method().as_str().to_string();
            let response = match (method.as_str(), path.as_str()) {
                ("GET", "/.well-known/oauth-protected-resource/mcp") => json_response(
                    200,
                    json!({ "resource": format!("{root}/mcp"), "authorization_servers": [format!("{root}/")], "scopes_supported": ["mcp:tools"] }),
                ),
                ("GET", "/.well-known/oauth-authorization-server") => json_response(
                    200,
                    json!({
                        "issuer": format!("{root}/"),
                        "authorization_endpoint": format!("{root}/authorize"),
                        "token_endpoint": format!("{root}/token"),
                        "registration_endpoint": format!("{root}/register"),
                        "response_types_supported": ["code"],
                        "code_challenge_methods_supported": ["S256"],
                        "token_endpoint_auth_methods_supported": ["client_secret_post"],
                    }),
                ),
                ("POST", "/register") => {
                    let n = counter.fetch_add(1, Ordering::SeqCst) + 1;
                    let mut client: Value = serde_json::from_str(&body).unwrap_or(json!({}));
                    client["client_id"] = format!("client-{n}").into();
                    client["client_secret"] = "secret".into();
                    json_response(201, client)
                }
                ("GET", "/authorize") => {
                    let code = format!("code-{}", codes.lock().unwrap().len() + 1);
                    codes.lock().unwrap().insert(code.clone(), query.get("client_id").cloned().unwrap_or_default());
                    let location = format!(
                        "{}?code={code}&state={}",
                        query.get("redirect_uri").cloned().unwrap_or_default(),
                        query.get("state").cloned().unwrap_or_default()
                    );
                    Response::from_string("").with_status_code(302).with_header(header("location", &location))
                }
                ("POST", "/token") => {
                    let params = form(&body);
                    let client = params.get("client_id").cloned().unwrap_or_default();
                    let valid = match params.get("grant_type").map(String::as_str) {
                        Some("authorization_code") => {
                            codes.lock().unwrap().remove(params.get("code").map(String::as_str).unwrap_or_default()).is_some()
                        }
                        Some("refresh_token") => params.contains_key("refresh_token"),
                        _ => false,
                    };
                    if valid {
                        let access = format!("access-{client}-{}", tokens.lock().unwrap().len());
                        tokens.lock().unwrap().insert(access.clone(), client);
                        json_response(
                            200,
                            json!({ "access_token": access, "token_type": "bearer", "expires_in": 3600, "refresh_token": "refresh" }),
                        )
                    } else {
                        json_response(400, json!({ "error": "invalid_grant" }))
                    }
                }
                ("POST", "/mcp") => {
                    let bearer = request
                        .headers()
                        .iter()
                        .find(|h| h.field.equiv("authorization"))
                        .map(|h| h.value.as_str().trim_start_matches("Bearer ").to_string());
                    let client = bearer.and_then(|b| tokens.lock().unwrap().get(&b).cloned());
                    match client {
                        None => json_response(401, json!({ "error": "invalid_token" })).with_header(header(
                            "www-authenticate",
                            &format!(
                                "Bearer error=\"invalid_token\", resource_metadata=\"{root}/.well-known/oauth-protected-resource/mcp\""
                            ),
                        )),
                        Some(client) => {
                            let message: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
                            let id = message.get("id").cloned();
                            let result = match message["method"].as_str().unwrap_or_default() {
                                "initialize" => json!({
                                    "protocolVersion": message["params"]["protocolVersion"],
                                    "capabilities": { "tools": {} },
                                    "serverInfo": { "name": "secure", "version": "0" }
                                }),
                                "tools/list" => {
                                    json!({ "tools": [{ "name": "whoami", "description": "Say which OAuth client is calling.", "inputSchema": { "type": "object", "properties": {} } }] })
                                }
                                "tools/call" => json!({ "content": [{ "type": "text", "text": json!({ "client": client }).to_string() }] }),
                                _ => Value::Null,
                            };
                            match id {
                                Some(id) => json_response(200, json!({ "jsonrpc": "2.0", "id": id, "result": result })),
                                None => Response::from_string("").with_status_code(202),
                            }
                        }
                    }
                }
                _ => Response::from_string("").with_status_code(405),
            };
            let _ = request.respond(response);
        }
    });
    OAuthServer { url: format!("{base}/mcp"), clients, server }
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

/// Stands in for the browser: follow the authorization redirect to the loopback callback.
async fn approve(url: String) -> mcptocodemode::error::Result<()> {
    let client = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap();
    let response = client.get(&url).send().await.map_err(|e| Error::new(e.to_string()))?;
    let location = response.headers().get("location").and_then(|v| v.to_str().ok()).map(str::to_string);
    let location = location.ok_or_else(|| Error::new(format!("No redirect from {url}")))?;
    client.get(location).send().await.map_err(|e| Error::new(e.to_string()))?;
    Ok(())
}

#[tokio::test]
async fn fails_without_a_sign_in_signs_in_connects_and_forgets() {
    mcptocodemode::http_client();
    let upstream = start_oauth_server();
    let dir = tempfile::tempdir().unwrap();
    let spec = ServerSpec::remote("secure", Transport::Http, &upstream.url);
    let options = || PoolOptions { oauth_dir: Some(dir.path().to_path_buf()), ..Default::default() };

    // serve, before login: a clear message, no browser, and no client registered upstream.
    let before = UpstreamPool::connect(vec![spec.clone()], options()).await;
    let failure = before.failures()[0].message.clone();
    assert!(failure.contains("secure needs you to sign in. Run: mcptocodemode login secure"), "{failure}");
    assert_eq!(upstream.clients.load(Ordering::SeqCst), 0);
    before.close().await;

    let opened: Arc<Mutex<Vec<String>>> = Arc::default();
    let seen = opened.clone();
    let port = free_port();
    let open: Opener = Arc::new(move |url: String| {
        seen.lock().unwrap().push(url.clone());
        Box::pin(approve(url))
    });
    let first = login(&spec, LoginOptions { dir: Some(dir.path().to_path_buf()), port: Some(port), open, timeout: None }).await.unwrap();
    assert_eq!(first, (1, false));
    assert_eq!(opened.lock().unwrap().len(), 1);
    assert_eq!(upstream.clients.load(Ordering::SeqCst), 1);
    let file = std::fs::read_dir(dir.path()).unwrap().next().unwrap().unwrap().path();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
    }
    let saved: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(saved["serverUrl"], upstream.url);
    assert!(saved["client"]["client_id"].is_string() && saved["tokens"]["access_token"].is_string());

    // serve, after login: connects with the saved tokens.
    let pool = UpstreamPool::connect(vec![spec.clone()], options()).await;
    let mode = common::pool_mode(&pool, 20_000);
    let result = mode.execute("return await secure.whoami();", None, false).await;
    assert!(result.ok, "{result:?}");
    assert!(result.result.unwrap()["client"].is_string());
    mode.close();
    pool.close().await;

    let refuse: Opener = Arc::new(|_| Box::pin(async { Err(Error::new("should not open a browser when already signed in")) }));
    let again =
        login(&spec, LoginOptions { dir: Some(dir.path().to_path_buf()), port: Some(port), open: refuse, timeout: None }).await.unwrap();
    assert_eq!(again, (1, true));

    logout(&spec, Some(dir.path().to_path_buf())).unwrap();
    let after = UpstreamPool::connect(vec![spec.clone()], options()).await;
    assert!(after.failures()[0].message.contains("needs you to sign in"));
    after.close().await;
}

#[tokio::test]
async fn reads_a_sign_in_saved_by_the_typescript_release() {
    // The file the TypeScript release wrote: { client, serverUrl, tokens }, named
    // by the first 32 hex digits of sha256(serverUrl).
    let upstream = start_oauth_server();
    let dir = tempfile::tempdir().unwrap();
    let file = mcptocodemode::oauth::oauth_file(dir.path(), &upstream.url);
    let name = file.file_name().unwrap().to_string_lossy().into_owned();
    assert_eq!(name.len(), 32 + ".json".len());
    // A refresh token works without a browser: the token endpoint issues a new access token.
    std::fs::write(
        &file,
        json!({ "client": { "client_id": "client-old", "client_secret": "secret" }, "serverUrl": upstream.url, "tokens": { "access_token": "expired", "token_type": "bearer", "refresh_token": "refresh" } })
            .to_string(),
    )
    .unwrap();
    let spec = ServerSpec::remote("secure", Transport::Http, &upstream.url);
    let pool = UpstreamPool::connect(vec![spec], PoolOptions { oauth_dir: Some(dir.path().to_path_buf()), ..Default::default() }).await;
    assert!(pool.failures().is_empty(), "{:?}", pool.failures());
    let mode = common::pool_mode(&pool, 20_000);
    let result = mode.execute("return await secure.whoami();", None, false).await;
    assert_eq!(result.result.unwrap()["client"], "client-old");
    let saved: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(saved["tokens"]["refresh_token"], "refresh");
    assert_ne!(saved["tokens"]["access_token"], "expired");
    mode.close();
    pool.close().await;
}

#[tokio::test]
async fn saves_a_remote_server_that_needs_a_sign_in_and_says_how() {
    let saved: Arc<Mutex<Vec<String>>> = Arc::default();
    let seen = saved.clone();
    let remote = RegistryServer {
        name: "com.acme/mcp".into(),
        description: String::new(),
        version: "1.0.0".into(),
        repository: None,
        publisher: Publisher::Owner,
        install: vec![InstallOption {
            kind: InstallKind::Remote,
            display: "https://mcp.acme.com".into(),
            needs: vec![],
            optional: vec![],
            build: Arc::new(|name, _env| ServerSpec::remote(name, Transport::Http, "https://mcp.acme.com")),
        }],
    };
    let context = InstallContext {
        lookup: Arc::new(move |_| {
            let remote = remote.clone();
            Box::pin(async move { Ok(Some(remote)) })
        }),
        connect: Arc::new(|_| Box::pin(async { Err(Error::with_kind("mcp did not connect", Kind::NeedsLogin)) })),
        confirm: Arc::new(|_| Box::pin(async { Ok(true) })),
        persist: Some(Arc::new(move |name, _| {
            seen.lock().unwrap().push(name);
            Box::pin(async { Ok(()) })
        })),
        env: Default::default(),
        saved_to: None,
    };
    let error = install_server("com.acme/mcp", &context).await.unwrap_err();
    assert_eq!(error, "com.acme/mcp is saved as \"acme\" and needs you to sign in. Run: mcptocodemode login acme, then restart the agent.");
    assert_eq!(*saved.lock().unwrap(), ["acme"]);
}
