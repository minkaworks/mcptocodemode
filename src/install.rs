//! Installing a registry server: ask a person, connect it, save it.

use crate::BoxFuture;
use crate::config::{Env, ServerSpec, Transport};
use crate::error::{Error, Kind};
use crate::registry::{InstallKind, InstallOption, Publisher, RegistryServer};
use crate::types::{ServerNamespace, ToolKind};
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// What a person is asked to approve.
#[derive(Debug, Clone)]
pub struct InstallRequest {
    pub server: RegistryServer,
    pub option: InstallOption,
    /// The name it gets in the catalog and the config file.
    pub local_name: String,
    /// Human-readable summary: publisher, exact command, variables it reads, where it is saved.
    pub message: String,
}

pub type Lookup = Arc<dyn Fn(String) -> BoxFuture<'static, Result<Option<RegistryServer>, String>> + Send + Sync>;
pub type Connect = Arc<dyn Fn(ServerSpec) -> BoxFuture<'static, crate::error::Result<ServerNamespace>> + Send + Sync>;
pub type Confirm = Arc<dyn Fn(InstallRequest) -> BoxFuture<'static, Result<bool, String>> + Send + Sync>;
pub type Persist = Arc<dyn Fn(String, Value) -> BoxFuture<'static, Result<(), String>> + Send + Sync>;

#[derive(Clone)]
pub struct InstallContext {
    pub lookup: Lookup,
    /// Connects the server now. `UpstreamPool::add` in the CLI.
    pub connect: Connect,
    /// `Ok(true)` to go ahead. `Err` when nobody can be asked.
    pub confirm: Confirm,
    /// Saves the server for the next start. Receives the entry with placeholders, never secret values.
    pub persist: Option<Persist>,
    pub env: Env,
    /// Shown in the confirmation.
    pub saved_to: Option<String>,
}

/// Install a registry server after a person confirms it, and connect it now.
/// Answers `{ server, ident, methods }`.
pub async fn install_server(name: &str, context: &InstallContext) -> Result<Value, String> {
    let Some(server) = (context.lookup)(name.to_string()).await? else {
        return Err(format!("No server named \"{name}\" in the registry. Use search to find one."));
    };
    let env = &context.env;
    let Some(option) = server.install.iter().find(|o| o.needs.iter().all(|n| env.contains_key(&n.name))).cloned() else {
        return Err(match server.install.first() {
            Some(first) => {
                let missing: Vec<String> = first.needs.iter().filter(|n| !env.contains_key(&n.name)).map(|n| n.name.clone()).collect();
                format!(
                    "{name} needs {}. Set {} in the environment mcptocodemode runs in and try again, or run: mcptocodemode add {name}",
                    missing.join(", "),
                    if missing.len() > 1 { "them" } else { "it" }
                )
            }
            None => format!("{name} has no package or remote mcptocodemode can run."),
        });
    };
    let local_name = local_name_of(&server.name);
    let request = InstallRequest {
        message: describe_install(&server, &option, context.saved_to.as_deref()),
        server: server.clone(),
        option: option.clone(),
        local_name: local_name.clone(),
    };
    if !(context.confirm)(request).await? {
        return Err(format!("Installing {name} was declined."));
    }
    let namespace = match (context.connect)(option.spec(&local_name, env)).await {
        Ok(namespace) => namespace,
        Err(error) => {
            // A remote server that wants an OAuth sign-in is saved anyway, so `login` can find it by name.
            if error.kind == Kind::NeedsLogin {
                if let Some(persist) = &context.persist {
                    persist(local_name.clone(), config_entry(&server, &option)).await?;
                }
                return Err(format!(
                    "{} is saved as \"{local_name}\" and needs you to sign in. Run: mcptocodemode login {local_name}, then restart the agent.",
                    server.name
                ));
            }
            return Err(error.message);
        }
    };
    if let Some(persist) = &context.persist {
        persist(local_name.clone(), config_entry(&server, &option)).await?;
    }
    let methods: Vec<Value> =
        namespace.tools.iter().filter(|t| t.kind != ToolKind::Protocol).map(|t| Value::String(t.method.clone())).collect();
    Ok(json!({ "server": namespace.ident, "ident": namespace.ident, "methods": methods }))
}

/// `io.github.github/github-mcp-server` becomes `github-mcp-server`. A generic
/// short name takes the publisher's instead, so `com.notion/mcp` and
/// `com.stripe/mcp` become `notion` and `stripe`, not two servers called `mcp`.
pub fn local_name_of(registry_name: &str) -> String {
    let mut parts = registry_name.split('/');
    let namespace = parts.next().unwrap_or_default();
    let short = parts.next().unwrap_or_default();
    let generic = ["mcp", "mcp-server", "server"].iter().any(|g| short.eq_ignore_ascii_case(g));
    if !short.is_empty() && !generic {
        return short.to_string();
    }
    let label = if namespace.len() > "io.github.".len() && namespace[.."io.github.".len()].eq_ignore_ascii_case("io.github.") {
        namespace["io.github.".len()..].to_string()
    } else {
        namespace.split('.').nth(1).unwrap_or(namespace).to_string()
    };
    if label.is_empty() { registry_name.to_string() } else { label }
}

pub fn describe_install(server: &RegistryServer, option: &InstallOption, saved_to: Option<&str>) -> String {
    let namespace = server.name.split('/').next().unwrap_or_default();
    let publisher = match (&server.publisher, &server.repository) {
        (Publisher::Owner, Some(repo)) => format!("{namespace}, which also owns {repo}"),
        (_, Some(repo)) => format!("{namespace} (repository {repo}, not verified as theirs)"),
        (_, None) => namespace.to_string(),
    };
    let mut lines = vec![
        format!("Install {} {} from the MCP registry?", server.name, server.version),
        format!("Publisher: {publisher}"),
        format!("{}: {}", if option.kind == InstallKind::Remote { "Connects to" } else { "Runs" }, option.display),
    ];
    if !option.needs.is_empty() {
        let names: Vec<&str> = option.needs.iter().map(|n| n.name.as_str()).collect();
        lines.push(format!("Reads from your environment: {}", names.join(", ")));
    }
    if !option.optional.is_empty() {
        lines.push(format!("Also reads, when set: {}", option.optional.join(", ")));
    }
    if let Some(saved_to) = saved_to.filter(|s| !s.is_empty()) {
        lines.push(format!("Saved to {saved_to} for next time."));
    }
    lines.join("\n")
}

/// The config entry to save: the same server, with `${VAR}` where a secret or variable goes.
pub fn config_entry(server: &RegistryServer, option: &InstallOption) -> Value {
    // A needed variable stays `${NAME}`. An optional one is `${NAME:-}`, empty when unset, not the literal text.
    let mut placeholders = Env::new();
    for need in &option.needs {
        placeholders.insert(need.name.clone(), format!("${{{}}}", need.name));
    }
    for name in &option.optional {
        placeholders.insert(name.clone(), format!("${{{name}:-}}"));
    }
    let spec = option.spec(&local_name_of(&server.name), &placeholders);
    let source = Value::String(format!("{}@{}", server.name, server.version));
    let mut out = Map::new();
    if spec.transport == Transport::Stdio {
        out.insert("command".into(), spec.command.clone().unwrap_or_default().into());
        if let Some(args) = spec.args.as_ref().filter(|a| !a.is_empty()) {
            out.insert("args".into(), json!(args));
        }
        if let Some(env) = spec.env.as_ref().filter(|e| !e.is_empty()) {
            out.insert("env".into(), Value::Object(env.iter().map(|(k, v)| (k.clone(), Value::String(v.clone()))).collect()));
        }
        out.insert("registry".into(), source);
        return Value::Object(out);
    }
    out.insert("type".into(), spec.transport.as_str().into());
    out.insert("url".into(), spec.url.clone().unwrap_or_default().into());
    if let Some(headers) = &spec.headers {
        out.insert("headers".into(), Value::Object(headers.iter().map(|(k, v)| (k.clone(), Value::String(v.clone()))).collect()));
    }
    out.insert("registry".into(), source);
    Value::Object(out)
}

/// `$XDG_CONFIG_HOME/mcptocodemode/servers.json`, or `~/.config/mcptocodemode/servers.json`. Discovery reads it.
pub fn user_config_path(env: &Env, home: &Path) -> PathBuf {
    let base = env.get("XDG_CONFIG_HOME").filter(|v| !v.is_empty()).map(PathBuf::from).unwrap_or_else(|| home.join(".config"));
    base.join("mcptocodemode").join("servers.json")
}

fn read_config(file: &Path) -> Result<Option<Map<String, Value>>, Error> {
    match std::fs::read_to_string(file) {
        Ok(text) => match serde_json::from_str::<Value>(&text) {
            Ok(Value::Object(map)) => Ok(Some(map)),
            Ok(_) => Ok(Some(Map::new())),
            Err(error) => Err(Error::new(format!("Could not read {}: {}", file.display(), error))),
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(Error::new(format!("Could not read {}: {}", file.display(), crate::config::io_message(&error)))),
    }
}

fn write_config(file: &Path, config: &Map<String, Value>) -> Result<(), Error> {
    let temp = PathBuf::from(format!("{}.{}.tmp", file.display(), std::process::id()));
    let text = format!("{}\n", crate::jsstr::pretty(&Value::Object(config.clone())));
    crate::cache::write_with_mode(&temp, &text, 0o600).map_err(|e| Error::new(crate::config::io_message(&e)))?;
    std::fs::rename(&temp, file).map_err(|e| Error::new(crate::config::io_message(&e)))
}

/// Remove one server from an `mcpServers` file. Returns its entry, or `None` when it was not there.
pub fn remove_server(file: &Path, local_name: &str) -> Result<Option<Value>, Error> {
    let Some(mut config) = read_config(file)? else { return Ok(None) };
    let Some(Value::Object(servers)) = config.get_mut("mcpServers") else { return Ok(None) };
    let Some(entry) = servers.shift_remove(local_name) else { return Ok(None) };
    if entry.is_null() {
        return Ok(None);
    }
    write_config(file, &config)?;
    Ok(Some(entry))
}

/// Add or replace one server in an `mcpServers` file, keeping everything else in it.
pub fn save_server(file: &Path, local_name: &str, entry: Value) -> Result<(), Error> {
    let mut config = read_config(file)?.unwrap_or_default();
    let mut servers = match config.get("mcpServers") {
        Some(Value::Object(map)) => map.clone(),
        _ => Map::new(),
    };
    servers.insert(local_name.to_string(), entry);
    config.insert("mcpServers".into(), Value::Object(servers));
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir).map_err(|e| Error::new(crate::config::io_message(&e)))?;
    }
    write_config(file, &config)
}
