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
