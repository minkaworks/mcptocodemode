//! Ports of cache.test.ts, upstream.test.ts, install.test.ts, and the pool part
//! of protocol.test.ts. Fixture servers are the binary's `test-fixture` modes.

mod common;

use mcptocodemode::cache::{CatalogCache, FileCache, default_cache_dir, spec_key};
use mcptocodemode::catalog::catalog_from_servers;
use mcptocodemode::codemode::{CodeMode, CodeModeOptions, RawDispatcher};
use mcptocodemode::config::{Env, ServerSpec, Transport};
use mcptocodemode::install::{InstallContext, config_entry, install_server, local_name_of, remove_server, save_server};
use mcptocodemode::mcp::client::Client;
use mcptocodemode::mcp::memory::linked_pair;
use mcptocodemode::registry::{InstallKind, InstallOption, Need, Publisher, RegistryServer};
use mcptocodemode::sandbox::WaitFor;
use mcptocodemode::server::{CodeModeServer, CodeModeServerOptions};
use mcptocodemode::types::{ListedTool, shared};
use mcptocodemode::upstream::{
    DEPTH_ENV, PoolOptions, UpstreamPool, call_upstream_tool, child_env, list_all_tools, nesting_depth, value_from_tool_result,
};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

fn cache() -> (tempfile::TempDir, Arc<FileCache>) {
    let dir = tempfile::tempdir().unwrap();
    let cache = Arc::new(FileCache::new(dir.path()));
    (dir, cache)
}

fn with_cache(cache: &Arc<FileCache>, prewarm: bool) -> PoolOptions {
    PoolOptions { cache: Some(cache.clone() as Arc<dyn CatalogCache>), prewarm, ..Default::default() }
}

fn exits(name: &str) -> ServerSpec {
    common::fixture(name, "exit")
}

// cache.test.ts
#[test]
fn keys_a_spec_by_everything_that_changes_it_and_never_stores_a_secret() {
    let mut spec = ServerSpec::remote("docs", Transport::Http, "https://example.com/mcp");
    spec.headers = Some(vec![("Authorization".into(), "Bearer s3cret".into())]);
    let mut other = spec.clone();
    other.headers = Some(vec![("Authorization".into(), "Bearer other".into())]);
    assert_eq!(spec_key(&spec), spec_key(&spec.clone()));
    assert_ne!(spec_key(&spec), spec_key(&other));
    let tiny = common::tiny();
    let mut flagged = tiny.clone();
    flagged.args.as_mut().unwrap().push("--flag".into());
    assert_ne!(spec_key(&tiny), spec_key(&flagged));

    let (dir, cache) = cache();
    let listed = vec![ListedTool::from_value(&json!({ "name": "search", "description": "Search docs." })).unwrap()];
    cache.write(&spec, &listed);
    assert_eq!(cache.read(&spec), Some(listed));
    let file = std::fs::read_dir(dir.path()).unwrap().next().unwrap().unwrap().path();
    assert!(!std::fs::read_to_string(file).unwrap().contains("s3cret"));
}

#[test]
fn treats_a_corrupt_entry_as_a_miss_and_picks_the_directory() {
    let (dir, cache) = cache();
    let tiny = common::tiny();
    std::fs::write(dir.path().join(format!("{}.json", spec_key(&tiny))), "{ nope").unwrap();
    assert_eq!(cache.read(&tiny), None);
    let env = |pairs: &[(&str, &str)]| -> Env { pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect() };
    let home = std::path::Path::new("/home/me");
    assert_eq!(default_cache_dir(&env(&[("CODEMODE_CACHE_DIR", "/c")]), home), std::path::PathBuf::from("/c"));
    assert_eq!(default_cache_dir(&env(&[("XDG_CACHE_HOME", "/x")]), home), std::path::Path::new("/x").join("mcptocodemode"));
    assert_eq!(default_cache_dir(&env(&[]), home), home.join(".cache").join("mcptocodemode"));
}

#[tokio::test]
async fn serves_a_cached_server_without_launching_it_until_the_first_call() {
    let (_dir, cache) = cache();
    let cold = UpstreamPool::start(vec![common::tiny()], with_cache(&cache, false));
    cold.ready().await;
    assert_eq!(cold.connected(), ["tiny"]);
    cold.close().await;

    let warm = UpstreamPool::start(vec![common::tiny()], with_cache(&cache, false));
    warm.ready().await;
    assert!(warm.connected().is_empty());
    assert!(warm.catalog().read().unwrap().servers[0].tools.iter().any(|t| t.method == "ping"));
    let mode = common::pool_mode(&warm, 20_000);
    let result = mode.execute("return await tiny.ping();", None, false).await;
    assert_eq!(result.result, Some(json!({ "ok": true })));
    assert_eq!(warm.connected(), ["tiny"]);
    mode.close();
    warm.close().await;
}

#[tokio::test]
async fn replaces_a_stale_cached_tool_list_when_the_server_connects() {
    let (_dir, cache) = cache();
    let tiny = common::tiny();
    cache.write(&tiny, &[ListedTool::from_value(&json!({ "name": "retired", "description": "Gone upstream." })).unwrap()]);
    let pool = UpstreamPool::start(vec![tiny.clone()], with_cache(&cache, false));
    let mode = common::pool_mode(&pool, 20_000);
    let stale = mode.execute("return await tiny.retired();", None, false).await;
    assert!(!stale.ok);
    assert!(stale.error.as_deref().unwrap().contains("no tool \"retired\""), "{stale:?}");
    assert!(pool.catalog().read().unwrap().servers[0].tools.iter().any(|t| t.method == "ping"));
    assert_eq!(cache.read(&tiny).unwrap().iter().map(|t| t.name.clone()).collect::<Vec<_>>(), ["ping"]);
    assert!(mode.execute("return await tiny.ping();", None, false).await.ok);
    mode.close();
    pool.close().await;
}

#[tokio::test]
async fn reports_a_cached_server_that_fails_on_its_first_call() {
    let (_dir, cache) = cache();
    let broken = exits("broken");
    cache.write(&broken, &[ListedTool::named("ping")]);
    let seen: Arc<Mutex<Vec<String>>> = Arc::default();
    let record = seen.clone();
    let options = PoolOptions {
        on_failure: Some(Arc::new(move |failure| record.lock().unwrap().push(failure.name.clone()))),
        ..with_cache(&cache, false)
    };
    let pool = UpstreamPool::start(vec![broken], options);
    let mode = common::pool_mode(&pool, 20_000);
    let result = mode.execute("return await broken.ping();", None, false).await;
    assert!(!result.ok);
    assert!(result.error.as_deref().unwrap().contains("broken did not connect"), "{result:?}");
    assert_eq!(*seen.lock().unwrap(), ["broken"]);
    assert_eq!(pool.failures().iter().map(|f| f.name.clone()).collect::<Vec<_>>(), ["broken"]);
    mode.close();
    pool.close().await;
}

#[tokio::test]
async fn prewarms_a_cached_server_in_the_background_without_holding_up_ready() {
    let (_dir, cache) = cache();
    cache.write(&common::tiny(), &[ListedTool::named("ping")]);
    let pool = UpstreamPool::start(vec![common::tiny()], with_cache(&cache, true));
    pool.ready().await;
    assert!(pool.connected().is_empty());
    let deadline = Instant::now() + Duration::from_secs(10);
    while pool.connected().is_empty() && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(pool.connected(), ["tiny"]);
    pool.close().await;
}

#[tokio::test]
async fn drops_the_clients_own_entry_for_this_server_and_remembers_it() {
    let (_dir, cache) = cache();
    let me = common::fixture("codemode", "self");
    let seen: Arc<Mutex<Vec<String>>> = Arc::default();
    let record = seen.clone();
    let options = PoolOptions {
        on_failure: Some(Arc::new(move |failure| record.lock().unwrap().push(failure.name.clone()))),
        ..with_cache(&cache, true)
    };
    let first = UpstreamPool::start(vec![me.clone(), common::tiny()], options);
    first.ready().await;
    assert_eq!(common::names(&first), ["tiny"]);
    assert!(first.failures().is_empty());
    assert!(seen.lock().unwrap().is_empty());
    assert!(cache.is_self(&me));
    let mode = common::pool_mode(&first, 20_000);
    assert!(mode.execute("return await tiny.ping();", None, false).await.ok);
    mode.close();
    first.close().await;

    let second = UpstreamPool::start(vec![me, common::tiny()], with_cache(&cache, false));
    second.ready().await;
    assert_eq!(common::names(&second), ["tiny"]);
    assert!(second.connected().is_empty());
    second.close().await;
}

// upstream.test.ts
#[tokio::test]
async fn calls_a_real_mcp_server_and_truncates_oversized_payloads() {
    use mcptocodemode::fixtures::{SimpleServer, SimpleTool, text_result, tool_error};
    let echo = SimpleTool {
        name: "echo".into(),
        description: "Echo a message.".into(),
        properties: json!({ "message": { "type": "string" } }),
        required: vec!["message".into()],
        output_schema: None,
        annotations: None,
        handler: Arc::new(|args| {
            Box::pin(async move {
                let message = args["message"].clone();
                json!({ "structuredContent": { "message": message }, "content": [{ "type": "text", "text": json!({ "message": message }).to_string() }] })
            })
        }),
    };
    let fail = SimpleTool {
        name: "fail".into(),
        description: "Always fails.".into(),
        properties: json!({}),
        required: vec![],
        output_schema: None,
        annotations: None,
        handler: Arc::new(|_| Box::pin(async { tool_error("nope") })),
    };
    let _ = text_result;
    let (client_side, server_side) = linked_pair();
    tokio::spawn(mcptocodemode::mcp::server::serve(server_side, Arc::new(SimpleServer::new("notes", "0").tool(echo).tool(fail))));
    let client = Arc::new(Client::connect(client_side, "mcptocodemode", "0").await.unwrap());
    let listed = list_all_tools(&client).await.unwrap();
    let catalog = shared(catalog_from_servers(&[("notes", listed)]));
    let dispatch_client = client.clone();
    let dispatcher: RawDispatcher = Arc::new(move |call, _| {
        let client = dispatch_client.clone();
        Box::pin(async move { call_upstream_tool(&client, &call.tool, &call.input, 50, None).await.map_err(|e| e.message) })
    });
    let mode = CodeMode::new(catalog, dispatcher, CodeModeOptions::default());
    let echoed = mode.execute(r#"return await notes.echo({ message: "hi" });"#, None, false).await;
    assert_eq!(echoed.result, Some(json!({ "message": "hi" })));
    let failed = mode.execute("return await notes.fail();", None, false).await;
    assert!(!failed.ok);
    assert!(failed.error.as_deref().unwrap().contains("nope"));
    let capped = value_from_tool_result(&json!({ "structuredContent": { "blob": "x".repeat(80) } }), 20, None).unwrap();
    assert_eq!(capped["truncated"], true);
    mode.close();
    client.close().await;
}

#[tokio::test]
async fn gives_up_on_a_server_that_never_answers_and_keeps_the_order_of_the_others() {
    let started = Instant::now();
    let pool = UpstreamPool::connect(
        vec![common::fixture("silent", "silent"), exits("gone")],
        PoolOptions { timeout_ms: Some(400), ..Default::default() },
    )
    .await;
    assert!(started.elapsed() < Duration::from_secs(5));
    let failures = pool.failures();
    assert_eq!(failures.iter().map(|f| f.name.clone()).collect::<Vec<_>>(), ["silent", "gone"]);
    assert!(failures[0].message.contains("no answer within 400 ms"), "{}", failures[0].message);
    pool.close().await;
}

#[test]
fn passes_the_next_depth_to_stdio_children() {
    let env = |pairs: &[(&str, &str)]| -> Env { pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect() };
    assert_eq!(nesting_depth(&env(&[])), 0);
    assert_eq!(nesting_depth(&env(&[(DEPTH_ENV, "2")])), 2);
    assert_eq!(nesting_depth(&env(&[(DEPTH_ENV, "nope")])), 0);
    let mut spec = ServerSpec::stdio("x", "x", &[]);
    spec.env = Some(vec![("TOKEN".into(), "t".into())]);
    let child = child_env(&spec, 1);
    assert_eq!(child.get("TOKEN").map(String::as_str), Some("t"));
    assert_eq!(child.get(DEPTH_ENV).map(String::as_str), Some("1"));
    assert!(child.get("PATH").is_some_and(|p| !p.is_empty()) || child.contains_key("Path"));
}

// protocol.test.ts: upstream isolation.
#[tokio::test]
async fn keeps_a_working_server_when_another_mcp_process_fails() {
    let pool = UpstreamPool::connect(vec![exits("broken"), common::tiny()], PoolOptions::default()).await;
    assert_eq!(pool.failures().iter().map(|f| f.name.clone()).collect::<Vec<_>>(), ["broken"]);
    {
        let catalog = pool.catalog();
        let catalog = catalog.read().unwrap();
        assert!(catalog.servers.iter().find(|s| s.name == "broken").unwrap().error.is_some());
        let ping = catalog.servers.iter().find(|s| s.name == "tiny").unwrap().tools.iter().find(|t| t.method == "ping").cloned().unwrap();
        assert_eq!(ping.annotations, Some(json!({ "readOnlyHint": true })));
    }
    let mode = common::pool_mode(&pool, 20_000);
    let result = mode
        .execute(
            r#"const pong = await tiny.ping();
        const memo = await tiny.resources.read({ uri: "https://example.com/memo/hello" });
        const prompt = await tiny.prompts.get({ name: "greet", arguments: { name: "ada" } });
        return { pong, memo, prompt };"#,
            None,
            false,
        )
        .await;
    assert!(result.ok, "{result:?}");
    let value = result.result.unwrap();
    assert_eq!(value["pong"], json!({ "ok": true }));
    assert_eq!(value["memo"]["text"], "hello");
    assert_eq!(value["prompt"]["messages"][0], json!({ "role": "user", "content": { "type": "text", "text": "Hello ada" } }));
    mode.close();
    pool.close().await;
}

// install.test.ts
fn tiny_registry_entry() -> RegistryServer {
    RegistryServer {
        name: "io.github.acme/tiny".into(),
        description: "Pong.".into(),
        version: "1.2.3".into(),
        repository: Some("https://github.com/acme/tiny".into()),
        publisher: Publisher::Owner,
        install: vec![InstallOption {
            kind: InstallKind::Npm,
            display: "npx -y @acme/tiny@1.2.3".into(),
            needs: vec![Need { name: "TINY_TOKEN".into(), secret: true, description: None }],
            optional: vec![],
            build: Arc::new(|name, env| {
                let mut spec = common::fixture(name, "tiny");
                spec.env = Some(vec![("TINY_TOKEN".into(), env.get("TINY_TOKEN").cloned().unwrap_or_default())]);
                spec
            }),
        }],
    }
}

type Asked = Arc<Mutex<Vec<String>>>;
type Saved = Arc<Mutex<Vec<(String, Value)>>>;

fn install_context(pool: &UpstreamPool, answer: bool, env: &[(&str, &str)]) -> (InstallContext, Asked, Saved) {
    let asked: Asked = Arc::default();
    let saved: Saved = Arc::default();
    let (ask, save, pool) = (asked.clone(), saved.clone(), pool.clone());
    let context = InstallContext {
        lookup: Arc::new(|name| Box::pin(async move { Ok((name == "io.github.acme/tiny").then(tiny_registry_entry)) })),
        connect: Arc::new(move |spec| {
            let pool = pool.clone();
            Box::pin(async move { pool.add(spec).await })
        }),
        confirm: Arc::new(move |request| {
            ask.lock().unwrap().push(request.message.clone());
            Box::pin(async move { Ok(answer) })
        }),
        persist: Some(Arc::new(move |name, entry| {
            save.lock().unwrap().push((name, entry));
            Box::pin(async { Ok(()) })
        })),
        env: env.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
        saved_to: Some("/home/me/.config/mcptocodemode/servers.json".into()),
    };
    (context, asked, saved)
}

#[tokio::test]
async fn install_asks_connects_binds_in_the_same_run_and_saves_without_the_secret() {
    let pool = UpstreamPool::start(vec![], PoolOptions::default());
    let (context, asked, saved) = install_context(&pool, true, &[("TINY_TOKEN", "s3cret")]);
    let catalog = pool.catalog();
    let dispatch_pool = pool.clone();
    let dispatcher: RawDispatcher = Arc::new(move |call, blobs| {
        let pool = dispatch_pool.clone();
        Box::pin(async move { pool.call(&call, 20_000, Some(&blobs)).await.map_err(|e| e.message) })
    });
    let options = CodeModeOptions {
        install: Some(Arc::new(move |name| {
            let context = context.clone();
            Box::pin(async move { install_server(&name, &context).await })
        })),
        ..Default::default()
    };
    let mode = CodeMode::new(catalog, dispatcher, options);
    let result = mode
        .execute(
            r#"const installed = await codemode.install("io.github.acme/tiny");
        return { installed, pong: await tiny.ping() };"#,
            None,
            false,
        )
        .await;
    assert!(result.ok, "{result:?}");
    let value = result.result.unwrap();
    assert_eq!(value["installed"]["server"], "tiny");
    assert_eq!(value["installed"]["methods"], json!(["ping"]));
    assert_eq!(value["pong"], json!({ "ok": true }));
    let message = asked.lock().unwrap()[0].clone();
    assert!(message.contains("Install io.github.acme/tiny 1.2.3 from the MCP registry?"));
    assert!(message.contains("Publisher: io.github.acme, which also owns https://github.com/acme/tiny"));
    assert!(message.contains("Runs: npx -y @acme/tiny@1.2.3"));
    assert!(message.contains("Reads from your environment: TINY_TOKEN"));
    let saved = json!(saved.lock().unwrap().iter().map(|(n, e)| json!([n, e])).collect::<Vec<_>>()).to_string();
    assert!(!saved.contains("s3cret"));
    assert!(saved.contains("${TINY_TOKEN}"));
    mode.close();
    pool.close().await;
}

#[tokio::test]
async fn install_connects_nothing_when_declined_or_a_secret_is_missing() {
    let pool = UpstreamPool::start(vec![], PoolOptions::default());
    let (declined, _, saved) = install_context(&pool, false, &[("TINY_TOKEN", "x")]);
    assert_eq!(install_server("io.github.acme/tiny", &declined).await.unwrap_err(), "Installing io.github.acme/tiny was declined.");
    let (missing, asked, _) = install_context(&pool, true, &[]);
    assert_eq!(
        install_server("io.github.acme/tiny", &missing).await.unwrap_err(),
        "io.github.acme/tiny needs TINY_TOKEN. Set it in the environment mcptocodemode runs in and try again, or run: mcptocodemode add io.github.acme/tiny"
    );
    assert!(asked.lock().unwrap().is_empty());
    assert!(install_server("io.github.acme/nope", &missing).await.unwrap_err().contains("No server named \"io.github.acme/nope\""));
    assert!(pool.catalog().read().unwrap().servers.is_empty());
    assert!(saved.lock().unwrap().is_empty());
    pool.close().await;
}

#[tokio::test]
async fn install_keeps_the_session_clock_still_while_the_person_decides() {
    let catalog = shared(Default::default());
    let options = CodeModeOptions {
        install: Some(Arc::new(|_| {
            Box::pin(async {
                tokio::time::sleep(Duration::from_millis(400)).await;
                Ok(json!({ "server": "slow" }))
            })
        })),
        ..Default::default()
    };
    let mode = common::mode(catalog.clone(), |_| Box::pin(async { Ok(Value::Null) }), options);
    let result = mode.execute(r#"return await codemode.install("x");"#, Some(150), false).await;
    assert_eq!(result.result, Some(json!({ "server": "slow" })), "{result:?}");
    let off = common::mode(catalog, |_| Box::pin(async { Ok(Value::Null) }), CodeModeOptions::default());
    let refused = off.execute(r#"return await codemode.install("x");"#, None, false).await;
    assert!(refused.error.as_deref().unwrap().contains("Start mcptocodemode with --registry"));
    mode.close();
    off.close();
}

#[test]
fn saves_and_removes_entries_next_to_the_servers_already_in_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("nested").join("servers.json");
    save_server(&file, "first", json!({ "command": "a" })).unwrap();
    let tiny = tiny_registry_entry();
    save_server(&file, "tiny", config_entry(&tiny, &tiny.install[0])).unwrap();
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(text.ends_with("}\n"));
    let saved: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(saved["mcpServers"].as_object().unwrap().keys().collect::<Vec<_>>(), ["first", "tiny"]);
    assert_eq!(saved["mcpServers"]["tiny"]["env"], json!({ "TINY_TOKEN": "${TINY_TOKEN}" }));
    assert_eq!(saved["mcpServers"]["tiny"]["registry"], "io.github.acme/tiny@1.2.3");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
    }
    std::fs::write(&file, "{ broken").unwrap();
    assert!(save_server(&file, "x", json!({})).unwrap_err().message.contains("Could not read"));

    let file = dir.path().join("servers.json");
    save_server(&file, "notion", json!({ "type": "http", "url": "https://mcp.notion.com/mcp" })).unwrap();
    save_server(&file, "linear", json!({ "type": "http", "url": "https://mcp.linear.app/mcp" })).unwrap();
    assert_eq!(remove_server(&file, "notion").unwrap(), Some(json!({ "type": "http", "url": "https://mcp.notion.com/mcp" })));
    assert_eq!(remove_server(&file, "notion").unwrap(), None);
    let left: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(left["mcpServers"].as_object().unwrap().keys().collect::<Vec<_>>(), ["linear"]);
}

#[test]
fn names_a_server_by_its_short_name_or_by_its_publisher() {
    assert_eq!(local_name_of("io.github.github/github-mcp-server"), "github-mcp-server");
    assert_eq!(local_name_of("com.notion/mcp"), "notion");
    assert_eq!(local_name_of("com.stripe/mcp"), "stripe");
    assert_eq!(local_name_of("io.github.acme/server"), "acme");
}

// Servers that are still connecting.

/// A client of `serve`'s three tools over a pool where `silent` never answers.
struct Waiting {
    pool: UpstreamPool,
    mode: Arc<CodeMode>,
    client: Client,
}

async fn waiting(specs: Vec<ServerSpec>, options: PoolOptions) -> Waiting {
    let pool = UpstreamPool::start(specs, options);
    let (wait_pool, call_pool) = (pool.clone(), pool.clone());
    let dispatcher: RawDispatcher = Arc::new(move |call, blobs| {
        let pool = call_pool.clone();
        Box::pin(async move { pool.call(&call, 20_000, Some(&blobs)).await.map_err(|e| e.message) })
    });
    let wait_for: WaitFor = Arc::new(move |server| {
        let pool = wait_pool.clone();
        Box::pin(async move { pool.ready_for(server.as_deref()).await })
    });
    let mode = Arc::new(CodeMode::new(pool.catalog(), dispatcher, CodeModeOptions { wait_for: Some(wait_for), ..Default::default() }));
    let (client_side, server_side) = linked_pair();
    tokio::spawn(mcptocodemode::mcp::server::serve(
        server_side,
        Arc::new(CodeModeServer::new(mode.clone(), CodeModeServerOptions::default())),
    ));
    let client = Client::connect(client_side, "test", "0").await.unwrap();
    Waiting { pool, mode, client }
}

impl Waiting {
    /// One tool call. `None` when it is still waiting after a while.
    async fn call(&self, tool: &str, arguments: Value, wait: Duration) -> Option<Value> {
        let answer = tokio::time::timeout(wait, self.client.call_tool(tool, arguments.as_object().unwrap())).await.ok()?;
        Some(answer.unwrap())
    }

    /// The same, for a call that must not wait for `silent`.
    async fn now(&self, tool: &str, arguments: Value) -> Value {
        let answer = self.call(tool, arguments, Duration::from_secs(20)).await.expect("waited for a server it does not use");
        assert!(self.connecting("silent"));
        answer
    }

    fn connecting(&self, name: &str) -> bool {
        self.pool.catalog().read().unwrap().servers.iter().any(|s| s.name == name && s.connecting())
    }

    async fn close(self) {
        self.mode.close();
        self.pool.close().await;
    }
}

fn silent() -> ServerSpec {
    common::fixture("silent", "silent")
}

fn gated(name: &str, gate: &std::path::Path) -> ServerSpec {
    let mut spec = common::fixture(name, "gated");
    spec.env = Some(vec![("FIXTURE_GATE".into(), gate.to_string_lossy().into_owned())]);
    spec
}

#[tokio::test]
async fn a_request_waits_only_for_the_servers_it_uses() {
    let w = waiting(vec![silent(), common::tiny()], PoolOptions::default()).await;
    let found = w.now("search", json!({ "query": "ping", "server": "tiny" })).await["structuredContent"].clone();
    assert_eq!(found["hits"][0]["method"], "ping");
    // A server whose tools are not known yet does not read as one without tools.
    assert_eq!(found["servers"][0], json!({ "name": "silent", "ident": "silent", "toolCount": 0, "connecting": true }));
    assert_eq!(found["servers"][1], json!({ "name": "tiny", "ident": "tiny", "toolCount": 1 }));
    let described = w.now("describe", json!({ "target": "tiny.ping" })).await;
    assert!(described.to_string().contains("tiny.ping"), "{described}");
    for code in [
        "return await tiny.ping();",
        r#"const { search } = codemode; const [hit] = (await search("ping", { server: "tiny" })).hits; await codemode.describe("tiny"); return await tiny[hit.method]();"#,
    ] {
        let ran = w.now("execute", json!({ "code": code })).await;
        assert_eq!(ran["structuredContent"]["result"], json!({ "ok": true }), "{ran}");
    }
    w.close().await;
}

#[tokio::test]
async fn a_request_about_every_server_waits_for_all_of_them() {
    let w = waiting(vec![silent(), common::tiny()], PoolOptions::default()).await;
    assert!(w.call("describe", json!({ "target": "tiny" }), Duration::from_secs(20)).await.is_some());
    let short = Duration::from_millis(300);
    assert!(w.call("search", json!({ "query": "ping" }), short).await.is_none());
    assert!(w.call("search", json!({ "query": "ping", "server": "" }), short).await.is_none());
    // The error lists the known servers, so it waits too.
    assert!(w.call("describe", json!({ "target": "nope.x" }), short).await.is_none());
    assert!(w.call("execute", json!({ "code": "return silent.x()" }), short).await.is_none());
    assert!(w.call("execute", json!({ "code": "return Object.keys(globalThis)" }), short).await.is_none());
    assert!(w.call("execute", json!({ "code": r#"return await codemode.search("ping")"# }), short).await.is_none());
    // Blocked inside the program, not before it. Closing the session ends the wait.
    assert!(w.call("execute", json!({ "code": r#"const { search } = codemode; return await search("ping")"# }), short).await.is_none());
    let started = Instant::now();
    w.close().await;
    assert!(started.elapsed() < Duration::from_secs(20));
}

#[tokio::test]
async fn a_program_that_reaches_a_server_without_naming_it_waits_for_it() {
    let dir = tempfile::tempdir().unwrap();
    let gate = dir.path().join("open");
    let w = waiting(vec![gated("late", &gate), silent(), common::tiny()], PoolOptions::default()).await;
    let ran = w.now("execute", json!({ "code": r#"state.get = (a, b) => eval(a + b); return await tiny.ping();"# })).await;
    assert_eq!(ran["structuredContent"]["ok"], true, "{ran}");
    assert!(w.connecting("late"));
    let opener = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(700)).await;
        std::fs::write(gate, "").unwrap();
    });
    // The wait is longer than the run's own time budget and does not spend it.
    let code =
        r#"const ns = state.get("la", "te"); return { keys: Object.keys(ns), pong: await ns.ping(), same: state.get("la", "te") === ns };"#;
    let ran = w.now("execute", json!({ "code": code, "timeout_ms": 500 })).await;
    assert_eq!(
        ran["structuredContent"]["result"],
        json!({ "keys": ["ping", "resources", "prompts"], "pong": { "ok": true }, "same": true }),
        "{ran}"
    );
    opener.await.unwrap();
    // Bound for good, and a program can still put its own value there.
    let ran = w.now("execute", json!({ "code": "const pong = await late.ping(); late = 5; return [pong, late];" })).await;
    assert_eq!(ran["structuredContent"]["result"], json!([{ "ok": true }, 5]), "{ran}");
    w.close().await;
}

#[tokio::test]
async fn a_server_that_fails_while_a_program_waits_reads_as_before() {
    let options = PoolOptions { timeout_ms: Some(1_500), ..Default::default() };
    let w = waiting(vec![silent(), common::tiny()], options).await;
    let wait = Duration::from_secs(20);
    // Not named, so the program starts before the failure is known.
    let code = r#"return [typeof eval("sil" + "ent"), (await tiny.ping()).ok];"#;
    let ran = w.call("execute", json!({ "code": code }), wait).await.unwrap();
    assert_eq!(ran["structuredContent"]["result"], json!(["undefined", true]), "{ran}");
    // The next run has no such global, as when every server had settled first.
    let ran = w.call("execute", json!({ "code": r#"return eval("sil" + "ent");"# }), wait).await.unwrap();
    assert!(ran["structuredContent"]["error"].as_str().unwrap().contains("silent is not defined"), "{ran}");
    let found = w.call("search", json!({ "query": "ping" }), wait).await.unwrap();
    assert_eq!(found["structuredContent"]["servers"][0]["error"], "no answer within 1500 ms");
    assert!(found["structuredContent"]["servers"][0].get("connecting").is_none());
    w.close().await;

    let options = PoolOptions { timeout_ms: Some(1_500), ..Default::default() };
    let w = waiting(vec![silent(), common::tiny()], options).await;
    let ran = w.call("execute", json!({ "code": "return await silent.x();" }), wait).await.unwrap();
    assert!(ran["structuredContent"]["error"].as_str().unwrap().contains("silent is not defined"), "{ran}");
    w.close().await;
}

#[tokio::test]
async fn an_entry_for_this_server_is_unknown_once_it_answers() {
    let w = waiting(vec![common::fixture("codemode", "self"), common::tiny()], PoolOptions::default()).await;
    let ran = w.call("describe", json!({ "target": "codemode" }), Duration::from_secs(20)).await.unwrap();
    assert_eq!(ran["content"][0]["text"], "Unknown server \"codemode\". Known servers: tiny");
    w.close().await;
}
