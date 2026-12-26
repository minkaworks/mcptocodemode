//! Port of registry.test.ts with a fake fetch.

use mcptocodemode::config::{Env, ServerSpec, Transport};
use mcptocodemode::registry::{Fetch, Publisher, RegistryClient, RegistryOptions, SyncResult, available_server};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

fn official() -> Value {
    json!({ "io.modelcontextprotocol.registry/official": { "status": "active", "isLatest": true } })
}

fn body() -> Value {
    json!({ "servers": [
        { "server": {
            "name": "io.github.someone/github-mcp-server", "description": "A copy.", "version": "1.0.0",
            "repository": { "url": "https://github.com/github/github-mcp-server" },
            "remotes": [{ "type": "streamable-http", "url": "https://copy.example.com/mcp" }],
        }, "_meta": official() },
        { "server": {
            "name": "io.github.github/github-mcp-server", "description": "Connect AI assistants to GitHub.", "version": "2.0.3",
            "repository": { "url": "https://github.com/github/github-mcp-server" },
            "packages": [{
                "registryType": "oci", "identifier": "ghcr.io/github/github-mcp-server:2.0.3", "transport": { "type": "stdio" },
                "environmentVariables": [{ "name": "GITHUB_PERSONAL_ACCESS_TOKEN", "isRequired": true, "isSecret": true }],
            }],
        }, "_meta": official() },
        { "server": {
            "name": "io.github.acme/notes", "version": "0.3.0",
            "repository": { "url": "https://github.com/acme/notes" },
            "packages": [
                { "registryType": "npm", "identifier": "@acme/notes-mcp", "version": "0.3.0", "packageArguments": [{ "type": "positional", "value": "--stdio" }] },
                { "registryType": "pypi", "identifier": "acme-notes", "version": "0.3.0" },
                { "registryType": "npm", "identifier": "@acme/needs-input", "packageArguments": [{ "type": "positional", "isRequired": true }] },
            ],
        }, "_meta": official() },
        { "server": { "name": "io.github.old/gone", "remotes": [{ "url": "https://gone.example.com" }] },
          "_meta": { "io.modelcontextprotocol.registry/official": { "status": "deleted" } } },
    ] })
}

fn env(pairs: &[(&str, &str)]) -> Env {
    pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
}

type Seen = Arc<Mutex<Vec<String>>>;

fn client(responses: Vec<(&'static str, Value)>) -> (RegistryClient, Seen) {
    let seen: Seen = Arc::default();
    let record = seen.clone();
    let fetch: Fetch = Arc::new(move |url: String| {
        record.lock().unwrap().push(url.clone());
        let path = url.replace("https://registry.test", "");
        let found = responses.iter().find(|(prefix, _)| path.starts_with(prefix)).map(|(_, body)| body.to_string());
        Box::pin(async move { Ok(found.map_or((404, "not found".to_string()), |body| (200, body))) })
    });
    let registry =
        RegistryClient::new(RegistryOptions { url: Some("https://registry.test".into()), fetch: Some(fetch), ..Default::default() });
    (registry, seen)
}

fn names(list: &[mcptocodemode::registry::RegistryServer]) -> Vec<String> {
    list.iter().map(|s| s.name.clone()).collect()
}

#[tokio::test]
async fn lists_latest_active_servers_publisher_owned_first_and_builds_launch_specs() {
    let (registry, seen) = client(vec![("/v0/servers?", body())]);
    let found = registry.search("github", 10).await.unwrap();
    assert_eq!(seen.lock().unwrap()[0], "https://registry.test/v0/servers?search=github&version=latest&limit=50");
    assert_eq!(names(&found), ["io.github.github/github-mcp-server", "io.github.someone/github-mcp-server", "io.github.acme/notes"]);
    let (github, copy, notes) = (&found[0], &found[1], &found[2]);
    assert!(matches!(github.publisher, Publisher::Owner));
    assert!(matches!(copy.publisher, Publisher::Namespace));

    let docker = &github.install[0];
    assert_eq!(docker.display, "docker run -i --rm -e GITHUB_PERSONAL_ACCESS_TOKEN ghcr.io/github/github-mcp-server:2.0.3");
    let mut expected = ServerSpec::stdio(
        "github",
        "docker",
        &["run", "-i", "--rm", "-e", "GITHUB_PERSONAL_ACCESS_TOKEN", "ghcr.io/github/github-mcp-server:2.0.3"],
    );
    expected.env = Some(vec![("GITHUB_PERSONAL_ACCESS_TOKEN".into(), "t0k".into())]);
    assert_eq!(docker.spec("github", &env(&[("GITHUB_PERSONAL_ACCESS_TOKEN", "t0k")])), expected);
    assert_eq!(
        notes.install.iter().map(|o| o.display.clone()).collect::<Vec<_>>(),
        ["npx -y @acme/notes-mcp@0.3.0 --stdio", "uvx acme-notes==0.3.0"]
    );
    assert_eq!(copy.install[0].spec("copy", &env(&[])), ServerSpec::remote("copy", Transport::Http, "https://copy.example.com/mcp"));

    // A repeated search is served from memory.
    registry.search("GitHub ", 5).await.unwrap();
    assert_eq!(seen.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn summarizes_a_server_for_the_model_with_what_it_needs_and_whether_that_is_set() {
    let (registry, _) = client(vec![("/v0/servers?", body())]);
    let github = registry.search("github", 5).await.unwrap().remove(0);
    let summary = available_server(&github, &env(&[]));
    assert_eq!(summary["name"], "io.github.github/github-mcp-server");
    assert_eq!(summary["needs"], json!(["GITHUB_PERSONAL_ACCESS_TOKEN"]));
    assert_eq!(summary["ready"], false);
    assert_eq!(available_server(&github, &env(&[("GITHUB_PERSONAL_ACCESS_TOKEN", "x")]))["ready"], true);
}

#[tokio::test]
async fn looks_a_server_up_by_name_and_reports_a_missing_one_as_none() {
    let entry = body()["servers"][2].clone();
    let (registry, seen) = client(vec![("/v0/servers/io.github.acme%2Fnotes/versions/latest", entry)]);
    assert_eq!(registry.get("io.github.acme/notes").await.unwrap().unwrap().version, "0.3.0");
    assert_eq!(seen.lock().unwrap()[0], "https://registry.test/v0/servers/io.github.acme%2Fnotes/versions/latest");
    assert!(registry.get("io.github.acme/nothing").await.unwrap().is_none());
}

#[tokio::test]
async fn gives_up_on_a_registry_that_does_not_answer() {
    let fetch: Fetch = Arc::new(|_| Box::pin(std::future::pending()));
    let registry = RegistryClient::new(RegistryOptions { search_timeout_ms: Some(50), fetch: Some(fetch), ..Default::default() });
    let error = registry.search("slow", 5).await.unwrap_err();
    assert!(error.message.contains("did not answer within 50 ms"), "{}", error.message);
}

#[tokio::test]
async fn keeps_a_local_index_full_sync_first_then_only_what_changed() {
    let dir = tempfile::tempdir().unwrap();
    let index_file = dir.path().join("registry-index.json");
    let requests: Seen = Arc::default();
    let phase = Arc::new(Mutex::new("full"));
    let (record, current) = (requests.clone(), phase.clone());
    let fetch: Fetch = Arc::new(move |url: String| {
        record.lock().unwrap().push(url.clone());
        let parsed = url::Url::parse(&url).unwrap();
        let cursor = parsed.query_pairs().find(|(k, _)| k == "cursor").map(|(_, v)| v.into_owned());
        let servers = body()["servers"].clone();
        let response = if *current.lock().unwrap() == "full" {
            let page = if cursor.as_deref() == Some("p2") { json!([servers[2]]) } else { json!([servers[0], servers[1]]) };
            json!({ "servers": page, "metadata": if cursor.is_some() { json!({}) } else { json!({ "nextCursor": "p2" }) } })
        } else {
            // The incremental sync: acme/notes was deleted upstream.
            json!({ "servers": [{ "server": { "name": "io.github.acme/notes" }, "_meta": { "io.modelcontextprotocol.registry/official": { "status": "deleted" } } }], "metadata": {} })
        };
        Box::pin(async move { Ok((200, response.to_string())) })
    });
    let options = RegistryOptions {
        url: Some("https://registry.test".into()),
        fetch: Some(fetch),
        index_file: Some(index_file),
        ..Default::default()
    };
    let registry = RegistryClient::new(options.clone());
    // Before the first sync, search asks the registry and starts building the index.
    registry.search("github", 5).await.unwrap();
    assert!(requests.lock().unwrap()[0].contains("search=github"));
    registry.sync(None).await.unwrap();
    assert!(requests.lock().unwrap().iter().all(|u| u.contains("version=latest") && !u.contains("updated_since")));
    let before = requests.lock().unwrap().len();
    assert_eq!(
        names(&registry.search("github", 10).await.unwrap()),
        ["io.github.github/github-mcp-server", "io.github.someone/github-mcp-server"]
    );
    assert_eq!(names(&registry.search("acme", 5).await.unwrap()), ["io.github.acme/notes"]);
    assert_eq!(requests.lock().unwrap().len(), before);

    // A new client reads the index from disk, and the next sync asks only for changes.
    *phase.lock().unwrap() = "incremental";
    let reopened = RegistryClient::new(options);
    assert_eq!(reopened.search("acme", 5).await.unwrap().len(), 1);
    assert_eq!(reopened.sync(None).await.unwrap(), SyncResult { servers: 2, full: false });
    assert!(requests.lock().unwrap().last().unwrap().contains("updated_since="));
    assert!(reopened.search("acme", 5).await.unwrap().is_empty());
}

#[tokio::test]
async fn follows_runtime_arguments_fixed_flags_optional_tokens_and_full_docker_commands() {
    let listing = json!({ "servers": [
        { "server": {
            "name": "io.github.github/github-mcp-server", "version": "2.0.3",
            "repository": { "url": "https://github.com/github/github-mcp-server" },
            "packages": [{
                "registryType": "oci", "identifier": "ghcr.io/github/github-mcp-server:2.0.3", "transport": { "type": "stdio" },
                "runtimeArguments": [
                    { "type": "named", "name": "-p", "value": "127.0.0.1:8085:8085" },
                    { "type": "named", "name": "-e", "value": "GITHUB_OAUTH_CALLBACK_PORT=8085" },
                    { "type": "named", "name": "-e", "value": "GITHUB_PERSONAL_ACCESS_TOKEN={token}", "variables": { "token": { "isSecret": true } } },
                ],
            }],
        } },
        { "server": {
            "name": "io.github.old/full-docker", "version": "0.16.0",
            "packages": [{
                "registryType": "oci", "identifier": "ghcr.io/old/server:0.16.0",
                "runtimeArguments": [
                    { "type": "positional", "value": "run" },
                    { "type": "named", "name": "-i" },
                    { "type": "named", "name": "--rm" },
                    { "type": "named", "name": "-e" },
                    { "type": "positional", "value": "OLD_TOKEN" },
                    { "type": "positional", "value": "ghcr.io/old/server" },
                ],
                "environmentVariables": [{ "name": "OLD_TOKEN", "isRequired": true, "isSecret": true }],
            }],
        } },
    ] });
    let (registry, _) = client(vec![("/v0/servers?", listing)]);
    let list = registry.search("github docker", 10).await.unwrap();
    let find = |name: &str| list.iter().find(|s| s.name == name).unwrap();
    let option = &find("io.github.github/github-mcp-server").install[0];
    assert_eq!(
        option.display,
        "docker run -i --rm -p 127.0.0.1:8085:8085 -e GITHUB_OAUTH_CALLBACK_PORT=8085 [-e GITHUB_PERSONAL_ACCESS_TOKEN] ghcr.io/github/github-mcp-server:2.0.3"
    );
    assert!(option.needs.is_empty());
    assert_eq!(option.optional, ["GITHUB_PERSONAL_ACCESS_TOKEN"]);
    assert!(!option.spec("github", &env(&[])).args.unwrap().iter().any(|a| a == "GITHUB_PERSONAL_ACCESS_TOKEN"));
    let with_token = option.spec("github", &env(&[("GITHUB_PERSONAL_ACCESS_TOKEN", "t")]));
    let args = with_token.args.clone().unwrap();
    assert!(args.iter().any(|a| a == "GITHUB_PERSONAL_ACCESS_TOKEN"));
    assert_eq!(with_token.env, Some(vec![("GITHUB_PERSONAL_ACCESS_TOKEN".into(), "t".into())]));
    assert!(!args.iter().any(|a| a == "t"));

    let old = &find("io.github.old/full-docker").install[0];
    assert_eq!(old.display, "docker run -i --rm -e OLD_TOKEN ghcr.io/old/server:0.16.0");
    assert_eq!(old.needs.iter().map(|n| n.name.clone()).collect::<Vec<_>>(), ["OLD_TOKEN"]);
}

fn entry(name: &str, description: &str, status: &str) -> Value {
    json!({
        "server": { "name": name, "description": description, "version": "1.0.0", "packages": [{ "registryType": "npm", "identifier": name }] },
        "_meta": { "io.modelcontextprotocol.registry/official": { "status": status } },
    })
}

/// A registry with an index file. Each sync gets the current `pages`; `None` is a network failure.
struct Indexed {
    options: RegistryOptions,
    pages: Arc<Mutex<Option<Vec<Vec<Value>>>>>,
    seen: Seen,
    file: std::path::PathBuf,
    _dir: tempfile::TempDir,
}

fn indexed(first: Vec<Value>) -> Indexed {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("registry-index.json");
    let pages = Arc::new(Mutex::new(Some(vec![first])));
    let seen: Seen = Arc::default();
    let (current, record) = (pages.clone(), seen.clone());
    let fetch: Fetch = Arc::new(move |url: String| {
        record.lock().unwrap().push(url.clone());
        let parsed = url::Url::parse(&url).unwrap();
        let at: usize = parsed.query_pairs().find(|(k, _)| k == "cursor").map_or(0, |(_, v)| v.parse().unwrap());
        let answer = current.lock().unwrap().as_ref().map(|pages| {
            let metadata = if at + 1 < pages.len() { json!({ "nextCursor": (at + 1).to_string() }) } else { json!({}) };
            json!({ "servers": pages[at], "metadata": metadata }).to_string()
        });
        Box::pin(async move { answer.map(|body| (200, body)).ok_or_else(|| "fetch failed".to_string()) })
    });
    let options = RegistryOptions {
        url: Some("https://registry.test".into()),
        fetch: Some(fetch),
        index_file: Some(file.clone()),
        ..Default::default()
    };
    Indexed { options, pages, seen, file, _dir: dir }
}

#[tokio::test]
async fn a_sync_rewrites_the_index_only_when_something_changed() {
    let notes = entry("io.github.acme/notes", "Notes.", "active");
    let setup = indexed(vec![notes.clone(), entry("io.github.acme/mail", "Mail.", "active")]);
    RegistryClient::new(setup.options.clone()).sync(None).await.unwrap();
    let stored = std::fs::read_to_string(&setup.file).unwrap();
    // The stored date has milliseconds, so a rewrite would differ.
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;

    for same in [vec![], vec![notes.clone()], vec![entry("io.github.acme/unknown", "", "deleted")]] {
        *setup.pages.lock().unwrap() = Some(vec![same]);
        let result = RegistryClient::new(setup.options.clone()).sync(None).await.unwrap();
        assert_eq!(result, SyncResult { servers: 2, full: false });
        assert_eq!(std::fs::read_to_string(&setup.file).unwrap(), stored);
    }

    // Several unchanged pages move the date forward, so they are not fetched again.
    *setup.pages.lock().unwrap() = Some(vec![vec![notes], vec![]]);
    RegistryClient::new(setup.options.clone()).sync(None).await.unwrap();
    let moved = std::fs::read_to_string(&setup.file).unwrap();
    assert_ne!(moved, stored);

    *setup.pages.lock().unwrap() = Some(vec![vec![entry("io.github.acme/notes", "Better notes.", "active")]]);
    RegistryClient::new(setup.options.clone()).sync(None).await.unwrap();
    let changed: Value = serde_json::from_str(&std::fs::read_to_string(&setup.file).unwrap()).unwrap();
    assert_eq!(changed["servers"][0]["description"], "Better notes.");
    assert_eq!(changed["servers"][1]["name"], "io.github.acme/mail");
}

#[tokio::test]
async fn the_first_search_refreshes_a_stored_index_once() {
    let wait = std::time::Duration::from_secs(5);
    let setup = indexed(vec![entry("io.github.acme/notes", "Notes.", "active")]);
    let first = RegistryClient::new(setup.options.clone());
    // Without an index there is nothing to refresh, and after a sync there is no need to.
    first.refresh_once(wait).await;
    first.sync(None).await.unwrap();
    first.refresh_once(wait).await;
    assert_eq!(setup.seen.lock().unwrap().len(), 1);

    *setup.pages.lock().unwrap() = Some(vec![vec![entry("io.github.acme/new", "New.", "active")]]);
    let session = RegistryClient::new(setup.options.clone());
    tokio::join!(session.refresh_once(wait), session.refresh_once(wait));
    session.refresh_once(wait).await;
    assert_eq!(names(&session.search("acme", 5).await.unwrap()), ["io.github.acme/notes", "io.github.acme/new"]);
    assert_eq!(setup.seen.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn a_failing_or_silent_registry_leaves_the_stored_index_searchable() {
    let setup = indexed(vec![entry("io.github.acme/notes", "Notes.", "active")]);
    RegistryClient::new(setup.options.clone()).sync(None).await.unwrap();

    *setup.pages.lock().unwrap() = None;
    let offline = RegistryClient::new(setup.options.clone());
    for _ in 0..3 {
        offline.refresh_once(std::time::Duration::from_secs(5)).await;
        assert_eq!(names(&offline.search("notes", 5).await.unwrap()), ["io.github.acme/notes"]);
    }
    assert_eq!(setup.seen.lock().unwrap().len(), 2);

    let silent: Fetch = Arc::new(|_| Box::pin(std::future::pending()));
    let hung = RegistryClient::new(RegistryOptions { fetch: Some(silent), ..setup.options.clone() });
    hung.refresh_once(std::time::Duration::from_millis(20)).await;
    assert_eq!(names(&hung.search("notes", 5).await.unwrap()), ["io.github.acme/notes"]);
}

#[tokio::test]
async fn a_missing_cut_or_foreign_index_file_is_rebuilt() {
    let setup = indexed(vec![entry("io.github.acme/notes", "Notes.", "active")]);
    let client = || RegistryClient::new(setup.options.clone());
    assert!(!client().has_index_file());
    client().sync(None).await.unwrap();
    assert!(client().has_index_file());
    let good = std::fs::read_to_string(&setup.file).unwrap();

    for bad in [
        String::new(),
        "{".into(),
        good[..good.len() / 2].to_string(),
        good.replace("registry.test", "registry.other"),
        good.replace("\"format\":1", "\"format\":2"),
    ] {
        std::fs::write(&setup.file, &bad).unwrap();
        assert!(!client().has_index_file(), "{bad}");
        assert!(!client().has_index().await, "{bad}");
    }
    // Damage in the middle passes the quick look, and reading the file still catches it.
    std::fs::write(&setup.file, good.replace("\"servers\":[", "\"servers\":[,")).unwrap();
    assert!(client().has_index_file());
    assert!(!client().has_index().await);
    assert_eq!(client().sync(None).await.unwrap(), SyncResult { servers: 1, full: true });
    assert!(client().has_index().await);
}

/// `serve --registry` with a stored index asks the registry for nothing until a search needs it.
/// The proxy stands in for the network and counts connections.
#[test]
fn serve_leaves_a_stored_index_alone_until_the_first_search() {
    use std::io::{BufRead, BufReader, Write};
    use std::process::{Command, Stdio};
    use std::time::Duration;

    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("notes.json");
    let bin = env!("CARGO_BIN_EXE_mcptocodemode");
    std::fs::write(&config, json!({ "mcpServers": { "notes": { "command": bin, "args": ["demo-upstream"] } } }).to_string()).unwrap();
    let server = json!({ "name": "io.github.acme/notes", "description": "Notes.", "version": "1.0.0", "packages": [{ "registryType": "npm", "identifier": "notes" }] });
    let index = json!({ "format": 1, "url": mcptocodemode::registry::DEFAULT_REGISTRY_URL, "syncedAt": "2026-12-01T00:00:00.000Z", "servers": [server] });
    std::fs::write(dir.path().join("registry-index.json"), index.to_string()).unwrap();
    let proxy = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}", proxy.local_addr().unwrap());
    let (connected, connections) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for stream in proxy.incoming() {
            drop(stream);
            let _ = connected.send(());
        }
    });

    let mut child = Command::new(bin)
        .args(["serve", "--registry", "--config", config.to_str().unwrap()])
        .env("CODEMODE_CACHE", "0")
        .env("CODEMODE_CACHE_DIR", dir.path())
        .env_remove("NO_PROXY")
        .env_remove("no_proxy")
        // Before HTTPS_PROXY: on Windows both spellings are the same variable.
        .env_remove("https_proxy")
        .env("HTTPS_PROXY", address)
        .env_remove("MCPTOCODEMODE_DEPTH")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut ask = |request: Value| {
        writeln!(stdin, "{request}").unwrap();
        let mut line = String::new();
        stdout.read_line(&mut line).unwrap();
        line
    };
    ask(
        json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "t", "version": "1" } } }),
    );
    assert!(connections.recv_timeout(Duration::from_millis(500)).is_err(), "contacted the registry before any search");

    let found = ask(
        json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": { "name": "search", "arguments": { "query": "notes" } } }),
    );
    assert!(found.contains("io.github.acme/notes"), "{found}");
    assert!(connections.recv_timeout(Duration::from_secs(5)).is_ok());
    drop(stdin);
    let _ = child.wait();
}
