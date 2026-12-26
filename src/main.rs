//! The `mcptocodemode` command. Started as `cm` (a symlink or a copy named
//! `cm`), it behaves the same and says `cm` in its usage text.

use mcptocodemode::cache::{FileCache, default_cache_dir};
use mcptocodemode::codemode::{CodeMode, CodeModeOptions, Discoverer, RawDispatcher};
use mcptocodemode::config::{Env, ServerSpec, load_configs, process_env};
use mcptocodemode::discover::{DiscoverOptions, discover_config, home_dir};
use mcptocodemode::install::{InstallContext, config_entry, install_server, local_name_of, remove_server, save_server, user_config_path};
use mcptocodemode::mcp::server::serve as serve_mcp;
use mcptocodemode::oauth::{Opener, open_browser};
use mcptocodemode::policy::read_only_policy;
use mcptocodemode::registry::{RegistryClient, RegistryOptions, available_server, is_vendor};
use mcptocodemode::server::{BareServer, CodeModeServer, CodeModeServerOptions, Ready, confirm_install};
use mcptocodemode::setup::{Launch, SetupOptions, run_setup};
use mcptocodemode::types::{Limits, ToolKind};
use mcptocodemode::ui::{self, Spinner, bold, cyan, dim, green, inverse};
use mcptocodemode::upstream::{LoginOptions, PoolOptions, UpstreamPool, login, logout, nesting_depth};
use mcptocodemode::{VERSION, agents::AgentEnvironment};
use serde_json::Value;
use std::sync::Arc;
use std::time::Duration;

struct Args {
    argv: Vec<String>,
}

impl Args {
    fn command(&self) -> Option<&str> {
        self.argv.get(1).map(String::as_str)
    }
    fn at(&self, index: usize) -> Option<&str> {
        self.argv.get(index).map(String::as_str)
    }
    fn has(&self, name: &str) -> bool {
        self.argv.iter().skip(1).any(|a| a == name)
    }
    /// Every value given after `name`. A value that starts with `--` is not one.
    fn flags(&self, name: &str) -> Vec<String> {
        let mut out = Vec::new();
        for i in 1..self.argv.len() {
            if self.argv[i] != name {
                continue;
            }
            if let Some(value) = self.argv.get(i + 1).filter(|v| !v.is_empty() && !v.starts_with("--")) {
                out.push(value.clone());
            }
        }
        out
    }
    fn flag(&self, name: &str) -> Option<String> {
        self.flags(name).pop()
    }
}

/// `cm` when started under that name, else `mcptocodemode`.
fn command_name(argv0: Option<&str>) -> &'static str {
    let base = argv0.map(|a| a.rsplit(['/', '\\']).next().unwrap_or(a)).unwrap_or("mcptocodemode");
    let base = base.strip_suffix(".exe").unwrap_or(base);
    if base == "cm" { "cm" } else { "mcptocodemode" }
}

fn usage(name: &str) -> String {
    [
        format!("{name} demo [--json]"),
        format!("{name} doctor [--config file ...] [--json]"),
        format!("{name} setup [--agents claude-code,codex,...] [--read-only] [--registry] [--npx] [--yes] [--dry-run] [--remove]"),
        format!("{name} serve [--config file ...] [--no-cache] [--prewarm] [--read-only [--allow server.method ...]] [--registry]"),
        format!("{name} sdk [--config file ...] [--out api.d.ts]"),
        format!("{name} list [--config file ...]"),
        format!("{name} find <words>"),
        format!("{name} index"),
        format!("{name} add <registry name> [--yes]"),
        format!("{name} remove <server>"),
        format!("{name} login <server> [--port 33418]"),
        format!("{name} logout <server>"),
        format!("{name} demo-upstream"),
        format!("{name} --version"),
        String::new(),
        "setup adds mcptocodemode to the coding agents on this machine. It shows what changes and asks first.".into(),
        "demo compares real MCP calls on synthetic mail without keys, configuration, or network access.".into(),
        "doctor checks configuration without starting servers or showing credentials. Exit 1 means an error was found.".into(),
        "A config file is this project's JSON, standard mcpServers JSON, or [mcp_servers.*] TOML.".into(),
        "With no --config, serve reads the MCP configs already on this machine.".into(),
        "One upstream that fails to connect is reported and skipped.".into(),
        "serve answers at once. A server whose tools are cached starts on its first call.".into(),
        "--prewarm starts cached servers in the background right away.".into(),
        "--read-only refuses methods their server does not mark read-only. --allow makes an exception.".into(),
        "list connects to every server and refreshes the cache.".into(),
        "--registry lets search list servers from the MCP registry and the code install one after you confirm.".into(),
        "find searches the MCP registry. index builds or updates its local copy, which makes find fast.".into(),
        "add saves a registry server to your config, after you confirm.".into(),
        "login signs in to a remote server with OAuth in your browser. serve then uses that sign-in.".into(),
        String::new(),
    ]
    .join("\n")
}

fn main() {
    let args = Args { argv: std::env::args().collect() };
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("tokio runtime");
    let code = match runtime.block_on(run(&args)) {
        Ok(code) => code,
        // A failed command prints one line.
        Err(message) => {
            eprintln!("mcptocodemode: {message}");
            1
        }
    };
    std::process::exit(code);
}

async fn run(args: &Args) -> Result<i32, String> {
    let name = command_name(args.at(0));
    let requested = args.command();
    let wants_help = matches!(requested, Some("--help" | "-h")) || args.argv.iter().skip(2).any(|a| a == "--help" || a == "-h");
    let command = if wants_help { None } else { requested };
    match command {
        Some("--version" | "-v") => {
            println!("mcptocodemode {VERSION}");
            Ok(0)
        }
        Some("demo") => {
            if args.argv.iter().skip(2).any(|a| a != "--json") {
                return Err("Usage: cm demo [--json]".into());
            }
            print!("{}", mcptocodemode::demo::run_demo(args.has("--json")).await?);
            Ok(0)
        }
        Some("doctor") => doctor(args),
        Some("demo-upstream") => {
            mcptocodemode::fixtures::serve_stdio(Arc::new(mcptocodemode::fixtures::notes_server())).await;
            Ok(0)
        }
        Some("test-fixture") => {
            mcptocodemode::fixtures::run_fixture(args.at(2).unwrap_or_default()).await?;
            Ok(0)
        }
        Some("serve") => serve(args).await,
        Some("sdk") => inspect(args, false).await,
        Some("list") => inspect(args, true).await,
        Some("find") => {
            let words: Vec<&str> = args.argv.iter().skip(2).filter(|a| !a.starts_with("--")).map(String::as_str).collect();
            find(name, &words.join(" ")).await
        }
        Some("index") => index(name).await,
        Some("add") => add(args, name).await,
        Some("remove") => remove(args, name),
        Some("setup") => {
            let options = SetupOptions {
                agents: args.flag("--agents").map(|a| a.split(',').map(|id| id.trim().to_string()).collect()),
                yes: args.has("--yes"),
                remove: args.has("--remove"),
                read_only: args.has("--read-only").then_some(true),
                registry: args.has("--registry").then_some(true),
                launch: if args.has("--npx") { Some(Launch::Npx) } else { args.has("--installed").then_some(Launch::Installed) },
                dry_run: args.has("--dry-run"),
                interactive: None,
                binary: None,
            };
            let result = run_setup(&AgentEnvironment::current(), options).await;
            Ok(if result.failed.is_empty() { 0 } else { 1 })
        }
        Some(kind @ ("login" | "logout")) => sign_in(args, name, kind).await,
        _ => {
            let text = usage(name);
            if wants_help || command.is_none() {
                print!("{text}");
                Ok(0)
            } else {
                eprint!("{text}");
                Ok(1)
            }
        }
    }
}

fn env_configs(args: &Args, env: &Env) -> Vec<String> {
    let mut paths = args.flags("--config");
    if paths.is_empty()
        && let Some(path) = env.get("CODEMODE_CONFIG").filter(|p| !p.is_empty())
    {
        paths.push(path.clone());
    }
    paths
}

fn doctor(args: &Args) -> Result<i32, String> {
    let rest: Vec<&String> = args.argv.iter().skip(2).collect();
    let mut i = 0;
    while i < rest.len() {
        if rest[i] == "--json" {
            i += 1;
            continue;
        }
        if rest[i] == "--config" && rest.get(i + 1).is_some_and(|v| !v.starts_with("--")) {
            i += 2;
            continue;
        }
        return Err("Usage: cm doctor [--config file ...] [--json]".into());
    }
    let options = DiscoverOptions::current();
    let configs = env_configs(args, &options.env);
    let report = mcptocodemode::doctor::diagnose(&options, &configs);
    if args.has("--json") {
        println!("{}", mcptocodemode::jsstr::pretty(&report.to_json()));
    } else {
        print!("{}", mcptocodemode::doctor::format_diagnosis(&report));
    }
    Ok(if report.ok { 0 } else { 1 })
}

/// `--registry` or `CODEMODE_REGISTRY=1`. Off by default: searching sends the query to the registry.
fn registry_on(args: &Args, env: &Env) -> bool {
    args.has("--registry") || env.get("CODEMODE_REGISTRY").map(String::as_str) == Some("1")
}

/// `--read-only` or `CODEMODE_READ_ONLY=1`. `--allow` alone implies nothing.
fn read_only(args: &Args, env: &Env) -> bool {
    args.has("--read-only") || env.get("CODEMODE_READ_ONLY").map(String::as_str) == Some("1")
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PoolKind {
    Serve,
    Sdk,
    List,
}

/// `serve` and `sdk` read the tool cache, so cached servers are not launched
/// up front. `list` connects to every server and rewrites the cache.
async fn open_pool(
    args: &Args,
    kind: PoolKind,
    extra: impl FnOnce(&UpstreamPool) -> CodeModeOptions,
) -> Result<(UpstreamPool, Arc<CodeMode>), String> {
    let env = process_env();
    let config_paths = env_configs(args, &env);
    let (servers, limits): (Vec<ServerSpec>, Limits) = if config_paths.is_empty() {
        let discovered = discover_config(&DiscoverOptions::current());
        for warning in &discovered.warnings {
            eprintln!("mcptocodemode: {warning}");
        }
        if !discovered.files.is_empty() {
            eprintln!("mcptocodemode: config {}", discovered.files.join(", "));
        }
        if discovered.servers.is_empty() {
            return Err(
                "No MCP servers found. Pass --config, or add servers to .mcp.json, mcp.json, or [mcp_servers.*] in a Grok or Codex config."
                    .into(),
            );
        }
        (discovered.servers, discovered.limits)
    } else {
        let config = load_configs(&config_paths, &env)?;
        (config.servers, config.limits)
    };

    let use_cache = !args.has("--no-cache") && env.get("CODEMODE_CACHE").map(String::as_str) != Some("0");
    let options = PoolOptions {
        cache: if use_cache {
            Some(Arc::new(FileCache::new(default_cache_dir(&env, &home_dir()))) as Arc<dyn mcptocodemode::cache::CatalogCache>)
        } else {
            None
        },
        prewarm: kind == PoolKind::Serve && args.has("--prewarm"),
        on_failure: Some(Arc::new(|failure| eprintln!("mcptocodemode: {} did not connect: {}", failure.name, failure.message))),
        ..Default::default()
    };
    let pool = if kind == PoolKind::List { UpstreamPool::connect(servers, options).await } else { UpstreamPool::start(servers, options) };
    {
        let pool = pool.clone();
        tokio::spawn(async move {
            pool.ready().await;
            let (usable, tools) = {
                let catalog = pool.catalog();
                let catalog = catalog.read().unwrap_or_else(|e| e.into_inner());
                let usable: Vec<_> = catalog.servers.iter().filter(|s| s.error.is_none()).collect();
                let tools: usize = usable.iter().map(|s| s.tools.iter().filter(|t| t.kind != ToolKind::Protocol).count()).sum();
                (usable.len(), tools)
            };
            let connected = pool.connected().len();
            let waiting = usable.saturating_sub(connected);
            let cached = if waiting > 0 { format!(", {waiting} from cache") } else { String::new() };
            eprintln!("mcptocodemode: {connected} connected{cached}, {tools} tools");
        });
    }
    let mut mode_options = extra(&pool);
    mode_options.limits = mcptocodemode::types::PartialLimits {
        timeout_ms: Some(limits.timeout_ms),
        memory_bytes: Some(limits.memory_bytes),
        max_calls: Some(limits.max_calls),
        max_code_chars: Some(limits.max_code_chars),
        max_result_chars: Some(limits.max_result_chars),
    };
    if read_only(args, &env) {
        mode_options.before_call = Some(read_only_policy(pool.catalog(), &args.flags("--allow")));
    }
    let dispatch_pool = pool.clone();
    let max_result = limits.max_result_chars;
    let dispatcher: RawDispatcher = Arc::new(move |call, blobs| {
        let pool = dispatch_pool.clone();
        Box::pin(async move { pool.call(&call, max_result, Some(&blobs)).await.map_err(|e| e.message) })
    });
    let mode = Arc::new(CodeMode::new(pool.catalog(), dispatcher, mode_options));
    Ok((pool, mode))
}

/// How long the first search waits for recent registry changes before it answers from the stored index.
const REGISTRY_REFRESH_WAIT: Duration = Duration::from_secs(2);

fn registry_client(sync_on_search: bool) -> RegistryClient {
    let env = process_env();
    RegistryClient::new(RegistryOptions {
        index_file: Some(default_cache_dir(&env, &home_dir()).join("registry-index.json")),
        sync_on_search: Some(sync_on_search),
        ..Default::default()
    })
}

async fn serve(args: &Args) -> Result<i32, String> {
    let env = process_env();
    if nesting_depth(&env) > 0 {
        // A client config that lists this server is read again by discovery.
        // Answer the handshake with nothing else, so the parent recognizes its
        // own entry and drops it instead of launching servers or reporting a failure.
        serve_mcp(mcptocodemode::mcp::stdio::own_stdio(), Arc::new(BareServer)).await;
        return Ok(0);
    }
    let registry = registry_on(args, &env).then(|| registry_client(true));
    if let Some(registry) = &registry
        && !registry.has_index_file()
    {
        // The first sync downloads the whole registry. With an index, nothing is read until a search needs it.
        let registry = registry.clone();
        tokio::spawn(async move {
            if let Err(error) = registry.sync(None).await {
                eprintln!("mcptocodemode: registry sync failed: {error}");
            }
        });
    }
    let save_to = user_config_path(&env, &home_dir());
    let session_slot: Arc<std::sync::OnceLock<Arc<mcptocodemode::mcp::server::Session>>> = Arc::default();
    let slot = session_slot.clone();
    let (pool, mode) = open_pool(args, PoolKind::Serve, |pool| {
        let Some(registry) = registry.clone() else { return CodeModeOptions::default() };
        let search_registry = registry.clone();
        let discover: Discoverer = Arc::new(move |query: String| {
            let registry = search_registry.clone();
            Box::pin(async move {
                let env = process_env();
                registry.refresh_once(REGISTRY_REFRESH_WAIT).await;
                let found = registry.search(&query, 5).await.map_err(|e| e.message)?;
                Ok(found.iter().map(|s| available_server(s, &env)).collect())
            })
        });
        let lookup_registry = registry.clone();
        let connect_pool = pool.clone();
        let persist_file = save_to.clone();
        let context = InstallContext {
            lookup: Arc::new(move |name| {
                let registry = lookup_registry.clone();
                Box::pin(async move { registry.get(&name).await.map_err(|e| e.message) })
            }),
            connect: Arc::new(move |spec| {
                let pool = connect_pool.clone();
                Box::pin(async move { pool.add(spec).await })
            }),
            confirm: Arc::new(move |request| {
                let slot = slot.clone();
                Box::pin(async move {
                    let Some(session) = slot.get().cloned() else {
                        return Err("The MCP connection is not ready yet".to_string());
                    };
                    confirm_install(&session, &request).await
                })
            }),
            persist: Some(Arc::new(move |name, entry| {
                let file = persist_file.clone();
                Box::pin(async move { save_server(&file, &name, entry).map_err(|e| e.message) })
            })),
            env: env.clone(),
            saved_to: Some(save_to.to_string_lossy().into_owned()),
        };
        CodeModeOptions {
            discover: Some(discover),
            install: Some(Arc::new(move |name: String| {
                let context = context.clone();
                Box::pin(async move { install_server(&name, &context).await })
            })),
            ..Default::default()
        }
    })
    .await?;
    let ready_pool = pool.clone();
    let ready: Ready = Arc::new(move || {
        let pool = ready_pool.clone();
        Box::pin(async move { pool.ready().await })
    });
    let server = CodeModeServer::new(
        mode.clone(),
        Some(ready),
        CodeModeServerOptions { read_only: read_only(args, &env), registry: registry.is_some() },
    );
    let handler = Arc::new(server.with_session_slot(session_slot));
    tokio::select! {
        _ = serve_mcp(mcptocodemode::mcp::stdio::own_stdio(), handler) => {}
        _ = shutdown_signal() => {}
    }
    mode.close();
    pool.close().await;
    Ok(0)
}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut term = signal(SignalKind::terminate()).expect("SIGTERM handler");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = term.recv() => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

async fn inspect(args: &Args, list: bool) -> Result<i32, String> {
    let (pool, mode) = open_pool(args, if list { PoolKind::List } else { PoolKind::Sdk }, |_| CodeModeOptions::default()).await?;
    pool.ready().await;
    let mut code = 0;
    if list {
        let catalog = mode.catalog.read().unwrap_or_else(|e| e.into_inner()).clone();
        let mut out = String::new();
        for server in &catalog.servers {
            if let Some(error) = &server.error {
                out.push_str(&format!("{} (did not connect: {error})\n", server.ident));
                continue;
            }
            let tools: Vec<_> = server.tools.iter().filter(|t| t.kind != ToolKind::Protocol).collect();
            out.push_str(&format!("{} ({})\n", server.ident, tools.len()));
            for tool in tools {
                out.push_str(&format!("  {}\n", tool.method));
            }
        }
        print!("{out}");
        if !pool.failures().is_empty() || catalog.servers.is_empty() {
            code = 1;
        }
    } else {
        let typescript = mode.sdk();
        match args.flag("--out") {
            Some(out) => {
                std::fs::write(&out, typescript).map_err(|e| mcptocodemode::config::io_message(&e))?;
                eprintln!("Wrote {out}");
            }
            None => print!("{typescript}"),
        }
    }
    mode.close();
    pool.close().await;
    Ok(code)
}

/// Cut a line to the terminal width with an ellipsis.
fn fit(text: &str, width: usize) -> String {
    if text.chars().count() > width { format!("{}…", text.chars().take(width - 1).collect::<String>()) } else { text.to_string() }
}

fn terminal_width() -> usize {
    std::env::var("COLUMNS").ok().and_then(|c| c.parse::<usize>().ok()).unwrap_or(100)
}

async fn find(name: &str, query: &str) -> Result<i32, String> {
    if query.is_empty() {
        return Err("usage: mcptocodemode find <words>".into());
    }
    ui::intro(&inverse(&bold(&format!(" {name} find {query} "))));
    // A one-off search should not keep the process alive building the index. `index` does that.
    let registry = registry_client(false);
    let indexed = registry.has_index().await;
    let searching = Spinner::start(if indexed {
        "Searching the MCP registry"
    } else {
        "Asking the MCP registry directly (no local index yet, 20 to 40 seconds)"
    });
    // Fetching what changed since the last sync takes a second.
    if indexed {
        let _ = registry.sync(None).await;
    }
    let results = match registry.search(query, 10).await {
        Ok(results) => results,
        Err(error) => {
            searching.error(&error.message);
            return Err(error.message);
        }
    };
    searching.stop(&if results.is_empty() {
        format!("No registry servers match \"{query}\"")
    } else {
        format!("{} servers match \"{query}\"", results.len())
    });
    let width = terminal_width().saturating_sub(4).max(40);
    let env = process_env();
    for server in &results {
        let item = available_server(server, &env);
        let text = |key: &str| item.get(key).and_then(Value::as_str).unwrap_or_default().to_string();
        let badge = if is_vendor(&text("name"), query) {
            green("[vendor]")
        } else if text("publisher") == "owner" {
            cyan("[owns repo]")
        } else {
            String::new()
        };
        let kind = text("kind");
        let how = if kind == "oci" { "docker".to_string() } else { kind };
        let needs: Vec<String> = item["needs"].as_array().into_iter().flatten().filter_map(|n| n.as_str().map(str::to_string)).collect();
        let ready = item["ready"] == true;
        let needs_text = if needs.is_empty() {
            String::new()
        } else {
            format!(" · needs {}{}", needs.join(", "), if ready { "" } else { " (not set)" })
        };
        println!(
            "{}\n{}  {}  {}{}",
            dim("│"),
            cyan("●"),
            bold(&text("name")),
            dim(&text("version")),
            if badge.is_empty() { String::new() } else { format!("  {badge}") }
        );
        let description = text("description");
        if !description.is_empty() {
            println!("{}  {}", dim("│"), fit(&description, width));
        }
        println!("{}  {}", dim("│"), dim(&fit(&format!("{how} · {}{needs_text}", text("runs")), width)));
    }
    if !indexed {
        ui::info(&format!("Run {} once (about a minute) and find answers instantly.", cyan(&format!("{name} index"))));
    }
    ui::outro(&match results.first() {
        Some(first) => format!("Install one: {}", cyan(&format!("{name} add {}", first.name))),
        None => "Try other words.".into(),
    });
    Ok(0)
}

fn thousands(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// Build or update the local registry index, with progress.
async fn index(name: &str) -> Result<i32, String> {
    ui::intro(&inverse(&bold(&format!(" {name} index "))));
    let registry = registry_client(true);
    let fresh = !registry.has_index().await;
    let progress = Arc::new(Spinner::start(if fresh {
        "Downloading the MCP registry (about 48,000 servers)"
    } else {
        "Fetching what changed in the MCP registry"
    }));
    let label = if fresh { "Downloading the MCP registry" } else { "Fetching changes" };
    let reporter = progress.clone();
    let on_progress = move |count: usize| reporter.message(&format!("{label}: {} servers", thousands(count)));
    match registry.sync(Some(&on_progress)).await {
        Ok(result) => progress.stop(&if result.full {
            format!("Indexed {} servers", thousands(result.servers))
        } else {
            format!("Up to date: {} servers", thousands(result.servers))
        }),
        Err(error) => {
            progress.error(&error.message);
            return Ok(1);
        }
    }
    ui::outro(&format!("Search it: {}", cyan(&format!("{name} find <words>"))));
    Ok(0)
}

fn tilde_home(path: &std::path::Path) -> String {
    let text = path.to_string_lossy().into_owned();
    let home = home_dir().to_string_lossy().into_owned();
    match text.strip_prefix(&home) {
        Some(rest) if !home.is_empty() => format!("~{rest}"),
        _ => text,
    }
}

fn strip_scheme(url: &str) -> &str {
    url.strip_prefix("https://").or_else(|| url.strip_prefix("http://")).unwrap_or(url)
}

/// Save a registry server to the user config after a person confirms in the terminal. Nothing runs yet.
async fn add(args: &Args, name: &str) -> Result<i32, String> {
    let Some(server_name) = args.at(2).filter(|n| !n.starts_with("--")) else {
        return Err("usage: mcptocodemode add <registry name> [--yes]".into());
    };
    ui::intro(&inverse(&bold(&format!(" {name} add {server_name} "))));
    let looking = Spinner::start("Looking it up in the MCP registry");
    let found = registry_client(true).get(server_name).await.map_err(|e| e.message)?;
    let Some(server) = found else {
        looking.error(&format!("No server named \"{server_name}\" in the registry"));
        ui::outro(&format!("Search for one: {}", cyan(&format!("{name} find <words>"))));
        return Ok(1);
    };
    looking.stop(&format!("{} {}", bold(&server.name), dim(&server.version)));
    let env = process_env();
    let Some(option) =
        server.install.iter().find(|o| o.needs.iter().all(|n| env.contains_key(&n.name))).or(server.install.first()).cloned()
    else {
        return Err(format!("{server_name} has no package or remote mcptocodemode can run."));
    };
    let file = user_config_path(&env, &home_dir());
    let local_name = local_name_of(&server.name);
    let namespace = server.name.split('/').next().unwrap_or_default();
    let publisher = match (&server.publisher, &server.repository) {
        (mcptocodemode::registry::Publisher::Owner, Some(repo)) => format!("{namespace}, which also owns {}", strip_scheme(repo)),
        (_, Some(repo)) => format!("{namespace}{}", dim(&format!("  (repository {}, not verified as theirs)", strip_scheme(repo)))),
        (_, None) => namespace.to_string(),
    };
    let reads: Vec<String> = option
        .needs
        .iter()
        .map(|n| format!("{}{}", n.name, if env.contains_key(&n.name) { green(" (set)") } else { dim(" (not set)") }))
        .collect();
    let mut lines = vec![
        format!("{}  {publisher}", dim("Publisher")),
        format!(
            "{}  {}",
            dim(if option.kind == mcptocodemode::registry::InstallKind::Remote { "Connects " } else { "Runs     " }),
            cyan(&option.display)
        ),
    ];
    if !reads.is_empty() {
        lines.push(format!("{}  {}", dim("Reads    "), reads.join(", ")));
    }
    if !option.optional.is_empty() {
        lines.push(format!("{}  {}", dim("Optional "), option.optional.join(", ")));
    }
    lines.push(format!("{}  \"{local_name}\" in {}", dim("Saved as "), tilde_home(&file)));
    ui::note("What gets saved", &lines.join("\n"));
    if !args.has("--yes") && ui::confirm("Save it?") != Some(true) {
        ui::cancel("Nothing saved.");
        return Ok(0);
    }
    save_server(&file, &local_name, config_entry(&server, &option)).map_err(|e| e.message)?;
    ui::success(&format!("Saved as \"{local_name}\""));
    let mut next = vec!["Restart your agent to load it.".to_string()];
    if option.kind == mcptocodemode::registry::InstallKind::Remote && option.needs.is_empty() {
        next.push(format!("If it asks you to sign in: {}", cyan(&format!("{name} login {local_name}"))));
    }
    let missing: Vec<&str> = option.needs.iter().filter(|n| !env.contains_key(&n.name)).map(|n| n.name.as_str()).collect();
    if !missing.is_empty() {
        let placeholders: Vec<String> = missing.iter().map(|m| format!("${{{m}}}")).collect();
        next.push(format!(
            "Set {} where your agent starts mcptocodemode. The config reads {}.",
            missing.join(", "),
            placeholders.join(", ")
        ));
    }
    ui::outro(&next.join("\n   "));
    Ok(0)
}

/// Take a server out of the config `add` writes, and forget its sign-in.
fn remove(args: &Args, name: &str) -> Result<i32, String> {
    let Some(server_name) = args.at(2).filter(|n| !n.starts_with("--")) else {
        return Err("usage: mcptocodemode remove <server>".into());
    };
    ui::intro(&inverse(&bold(&format!(" {name} remove {server_name} "))));
    let file = user_config_path(&process_env(), &home_dir());
    let Some(entry) = remove_server(&file, server_name).map_err(|e| e.message)? else {
        ui::error(&format!("No server named \"{server_name}\" in {}. remove only edits the servers add saved.", tilde_home(&file)));
        ui::outro("Nothing changed.");
        return Ok(1);
    };
    let url = entry.get("url").and_then(Value::as_str);
    if let Some(url) = url {
        let spec = ServerSpec::remote(server_name, mcptocodemode::config::Transport::Http, url);
        let _ = logout(&spec, None);
    }
    ui::success(&format!("Removed {server_name}{}", if url.is_some() { " and forgot its sign-in" } else { "" }));
    ui::outro("Restart your agent to drop it.");
    Ok(0)
}

/// The configured server called `name`, from --config or discovery.
fn configured_server(args: &Args, name: &str) -> Result<ServerSpec, String> {
    let env = process_env();
    let paths = env_configs(args, &env);
    let servers = if paths.is_empty() { discover_config(&DiscoverOptions::current()).servers } else { load_configs(&paths, &env)?.servers };
    match servers.iter().find(|s| s.name == name) {
        Some(spec) => Ok(spec.clone()),
        None => {
            let names: Vec<&str> = servers.iter().map(|s| s.name.as_str()).collect();
            Err(format!(
                "No configured server named \"{name}\". Configured: {}",
                if names.is_empty() { "none".to_string() } else { names.join(", ") }
            ))
        }
    }
}

async fn sign_in(args: &Args, name: &str, kind: &str) -> Result<i32, String> {
    let Some(server_name) = args.at(2).filter(|n| !n.starts_with("--")) else {
        return Err(format!("usage: mcptocodemode {kind} <server>"));
    };
    ui::intro(&inverse(&bold(&format!(" {name} {kind} {server_name} "))));
    let spec = configured_server(args, server_name)?;
    if kind == "logout" {
        logout(&spec, None).map_err(|e| e.message)?;
        ui::outro(&format!("Forgot the sign-in for {server_name}."));
        return Ok(0);
    }
    let port = match args.flag("--port") {
        Some(port) => Some(port.parse::<u16>().map_err(|_| format!("--port {port} is not a port number"))?),
        None => None,
    };
    let waiting = Spinner::start(&format!("Connecting to {}", spec.url.clone().unwrap_or_default()));
    let open: Opener = Arc::new(|url: String| {
        Box::pin(async move {
            ui::info(&format!("Waiting for you to sign in in the browser. If the browser does not open, visit:\n{url}"));
            open_browser(&url);
            Ok(())
        })
    });
    match login(&spec, LoginOptions { dir: None, port, open, timeout: None }).await {
        Ok((tools, already)) => {
            waiting.stop(&if already { format!("Already signed in · {tools} tools") } else { format!("Signed in · {tools} tools") });
            ui::outro(if already { "Nothing to do." } else { "Restart your agent to use it." });
            Ok(0)
        }
        Err(error) => {
            waiting.error(&error.message);
            Ok(1)
        }
    }
}
