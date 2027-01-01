//! The coding agents MCPtoCodeMode can be added to, and how each is changed.

use crate::config::{Env, parse_config, parse_json_loose};
use crate::discover::Platform;
use serde_json::{Map, Value};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// The name MCPtoCodeMode is registered under in every agent.
pub const AGENT_SERVER_NAME: &str = "codemode";

/// Where OpenCode lists servers, as JSON pointers: `mcp`, and `mcp.servers` since OpenCode 2.
const OPENCODE_GROUPS: &[&str] = &["/mcp", "/mcp/servers"];

#[derive(Debug, Clone)]
pub struct AgentEnvironment {
    pub home: PathBuf,
    pub env: Env,
    pub platform: Platform,
}

impl AgentEnvironment {
    pub fn current() -> Self {
        AgentEnvironment { home: crate::discover::home_dir(), env: crate::config::process_env(), platform: Platform::current() }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum How {
    ClaudeCode,
    Codex,
    Grok,
    Pi,
    OpenCode,
    /// Cursor and Claude Desktop: an edit to `mcpServers` in their file.
    EditFile,
}

/// One coding agent MCPtoCodeMode can be added to.
#[derive(Debug, Clone)]
pub struct AgentTarget {
    pub id: String,
    pub name: String,
    /// Where the entry lands, shown before anything changes.
    pub where_: String,
    /// How the change is made: the agent's own command, or an edit to its file.
    pub method: String,
    pub detected: bool,
    /// Whether a server named `codemode` is already there.
    pub added: bool,
    how: How,
    file: PathBuf,
    context: AgentEnvironment,
}

impl AgentTarget {
    pub async fn add(&self, command: &str, args: &[String]) -> Result<(), String> {
        let name = AGENT_SERVER_NAME.to_string();
        let tail = || -> Vec<String> { std::iter::once(command.to_string()).chain(args.iter().cloned()).collect() };
        match self.how {
            How::ClaudeCode => {
                if has_server(&self.file) {
                    self.run("claude", &["mcp", "remove", "-s", "user", AGENT_SERVER_NAME]).await?;
                }
                let mut argv: Vec<String> = ["mcp", "add", "-s", "user", AGENT_SERVER_NAME, "--"].map(String::from).to_vec();
                argv.extend(tail());
                self.run_owned("claude", argv).await
            }
            How::Codex => {
                if has_server(&self.file) {
                    self.run("codex", &["mcp", "remove", AGENT_SERVER_NAME]).await?;
                }
                let mut argv: Vec<String> = ["mcp", "add", AGENT_SERVER_NAME, "--"].map(String::from).to_vec();
                argv.extend(tail());
                self.run_owned("codex", argv).await
            }
            // `grok mcp add` adds or updates.
            How::Grok => {
                let mut argv = vec!["mcp".into(), "add".into(), name, command.to_string(), "--".into()];
                argv.extend(args.iter().cloned());
                self.run_owned("grok", argv).await
            }
            // `pi mcp add` adds or replaces.
            How::Pi => {
                let mut argv: Vec<String> = ["mcp", "add", AGENT_SERVER_NAME, "--"].map(String::from).to_vec();
                argv.extend(tail());
                self.run_owned("pi", argv).await
            }
            How::OpenCode => {
                // OpenCode has no `mcp remove`, so an update removes the old entry from the file first.
                if has_opencode_server(&self.file) {
                    remove_json(&self.file, OPENCODE_GROUPS, AGENT_SERVER_NAME)?;
                }
                let mut argv: Vec<String> = ["mcp", "add", "--global", AGENT_SERVER_NAME, "--"].map(String::from).to_vec();
                argv.extend(tail());
                self.run_owned("opencode", argv).await
            }
            How::EditFile => {
                let mut entry = Map::new();
                entry.insert("command".into(), command.into());
                entry.insert("args".into(), Value::Array(args.iter().map(|a| Value::String(a.clone())).collect()));
                edit_json(&self.file, ("mcpServers", AGENT_SERVER_NAME), Value::Object(entry))
            }
        }
    }

    pub async fn remove(&self) -> Result<(), String> {
        match self.how {
            How::ClaudeCode => self.run("claude", &["mcp", "remove", "-s", "user", AGENT_SERVER_NAME]).await,
            How::Codex => self.run("codex", &["mcp", "remove", AGENT_SERVER_NAME]).await,
            How::Grok => self.run("grok", &["mcp", "remove", AGENT_SERVER_NAME]).await,
            How::Pi => self.run("pi", &["mcp", "remove", AGENT_SERVER_NAME]).await,
            How::OpenCode => remove_json(&self.file, OPENCODE_GROUPS, AGENT_SERVER_NAME),
            How::EditFile => remove_json(&self.file, &["/mcpServers"], AGENT_SERVER_NAME),
        }
    }

    async fn run(&self, command: &str, args: &[&str]) -> Result<(), String> {
        self.run_owned(command, args.iter().map(|a| a.to_string()).collect()).await
    }

    async fn run_owned(&self, command: &str, args: Vec<String>) -> Result<(), String> {
        run_tool(&self.context, command, &args).await
    }
}

/// Every agent this knows, with whether it is on this machine and already has `codemode`.
pub fn detect_agents(context: &AgentEnvironment) -> Vec<AgentTarget> {
    let home = &context.home;
    let target = |id: &str, name: &str, where_: String, method: &str, detected: bool, added: bool, how: How, file: PathBuf| AgentTarget {
        id: id.into(),
        name: name.into(),
        where_,
        method: method.into(),
        detected,
        added,
        how,
        file,
        context: context.clone(),
    };
    let on = |command: &str| on_path(&context.env, context.platform, command).is_some();
    let mut out = Vec::new();

    let claude = home.join(".claude.json");
    out.push(target(
        "claude-code",
        "Claude Code",
        format!("{}, user scope", tilde(&claude, context)),
        "claude mcp add",
        on("claude"),
        has_server(&claude),
        How::ClaudeCode,
        claude,
    ));

    let codex = home.join(".codex").join("config.toml");
    out.push(target("codex", "Codex", tilde(&codex, context), "codex mcp add", on("codex"), has_server(&codex), How::Codex, codex));

    let cursor = home.join(".cursor").join("mcp.json");
    let cursor_detected = home.join(".cursor").exists() || on("cursor") || on("cursor-agent");
    out.push(target(
        "cursor",
        "Cursor",
        tilde(&cursor, context),
        "edits the file",
        cursor_detected,
        has_server(&cursor),
        How::EditFile,
        cursor,
    ));

    let grok = home.join(".grok").join("config.toml");
    out.push(target("grok", "Grok", tilde(&grok, context), "grok mcp add", on("grok"), has_server(&grok), How::Grok, grok));

    let config_home =
        context.env.get("XDG_CONFIG_HOME").filter(|v| !v.is_empty()).map(PathBuf::from).unwrap_or_else(|| home.join(".config"));
    let dir = config_home.join("opencode");
    let json = dir.join("opencode.json");
    let jsonc = dir.join("opencode.jsonc");
    let opencode = if jsonc.exists() && !json.exists() { jsonc.clone() } else { json.clone() };
    out.push(target(
        "opencode",
        "OpenCode",
        tilde(&opencode, context),
        "opencode mcp add",
        on("opencode"),
        has_opencode_server(&json) || has_opencode_server(&jsonc),
        How::OpenCode,
        opencode,
    ));

    let pi = home.join(".pi").join("agent").join("mcp.json");
    out.push(target("pi", "Pi", tilde(&pi, context), "pi mcp add", on("pi"), has_server(&pi), How::Pi, pi));

    let desktop_dir = match context.platform {
        Platform::Darwin => home.join("Library").join("Application Support").join("Claude"),
        Platform::Win32 => {
            context.env.get("APPDATA").map(PathBuf::from).unwrap_or_else(|| home.join("AppData").join("Roaming")).join("Claude")
        }
        Platform::Linux => home.join(".config").join("Claude"),
    };
    let desktop = desktop_dir.join("claude_desktop_config.json");
    out.push(target(
        "claude-desktop",
        "Claude Desktop",
        tilde(&desktop, context),
        "edits the file",
        desktop_dir.exists(),
        has_server(&desktop),
        How::EditFile,
        desktop,
    ));
    out
}

/// Whether a config file lists a server called `codemode`, in any format the discovery reads.
fn has_server(file: &Path) -> bool {
    let Ok(text) = std::fs::read_to_string(file) else { return false };
    let parsed = parse_config(&text, &file.to_string_lossy(), &Env::new());
    parsed.servers.iter().any(|s| s.name == AGENT_SERVER_NAME)
}

/// Whether an OpenCode config lists `codemode` in any of the places OpenCode reads.
fn has_opencode_server(file: &Path) -> bool {
    let Ok(text) = std::fs::read_to_string(file) else { return false };
    let Ok(config) = parse_json_loose(&text) else { return false };
    OPENCODE_GROUPS.iter().any(|group| config.pointer(group).and_then(|servers| servers.get(AGENT_SERVER_NAME)).is_some())
}

/// Set one key in a JSON config, after copying the file to
/// `<file>.mcptocodemode.bak`. A file with comments is left alone, since
/// rewriting it would drop them.
pub fn edit_json(file: &Path, key_path: (&str, &str), value: Value) -> Result<(), String> {
    let (group, key) = key_path;
    let mut config = read_json(file, &format!("{group}.{key}"))?;
    let mut servers = match config.get(group) {
        Some(Value::Object(map)) => map.clone(),
        _ => Map::new(),
    };
    servers.insert(key.to_string(), value);
    config[group] = Value::Object(servers);
    write_json(file, &config)
}

/// Delete one key from every group (a JSON pointer) that has it, with the same
/// backup and the same refusal as `edit_json`. Fails when no group has it.
fn remove_json(file: &Path, groups: &[&str], key: &str) -> Result<(), String> {
    let places: Vec<String> = groups.iter().map(|group| format!("{}.{key}", group[1..].replace('/', "."))).collect();
    let places = places.join(" or ");
    let mut config = read_json(file, &places)?;
    let mut removed = false;
    for group in groups {
        if let Some(Value::Object(servers)) = config.pointer_mut(group) {
            removed |= servers.shift_remove(key).is_some();
        }
    }
    if !removed {
        return Err(format!("{} has no {places}. Nothing was removed", file.display()));
    }
    write_json(file, &config)
}

/// The object in a JSON config, empty when there is none. `places` is what to edit by hand if it has comments.
fn read_json(file: &Path, places: &str) -> Result<Value, String> {
    let text = match std::fs::read_to_string(file) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(crate::config::io_message(&error)),
    };
    if text.trim().is_empty() {
        return Ok(Value::Object(Map::new()));
    }
    match serde_json::from_str::<Value>(&text) {
        Ok(config @ Value::Object(_)) => Ok(config),
        Ok(_) => Ok(Value::Object(Map::new())),
        Err(_) => Err(format!("{} is not plain JSON (it may have comments). Edit it by hand: {places}", file.display())),
    }
}

/// Replace a JSON config, after copying the old file to its backup.
fn write_json(file: &Path, config: &Value) -> Result<(), String> {
    let has_text = std::fs::metadata(file).is_ok_and(|meta| meta.len() > 0);
    if has_text {
        std::fs::copy(file, format!("{}.mcptocodemode.bak", file.display())).map_err(|e| crate::config::io_message(&e))?;
    }
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir).map_err(|e| crate::config::io_message(&e))?;
    }
    let temp = PathBuf::from(format!("{}.{}.tmp", file.display(), std::process::id()));
    let mode = if has_text { file_mode(file) } else { 0o600 };
    let body = format!("{}\n", crate::jsstr::pretty(config));
    crate::cache::write_with_mode(&temp, &body, mode).map_err(|e| crate::config::io_message(&e))?;
    std::fs::rename(&temp, file).map_err(|e| crate::config::io_message(&e))
}

#[cfg(unix)]
fn file_mode(file: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(file).map(|m| m.permissions().mode() & 0o777).unwrap_or(0o600)
}

#[cfg(not(unix))]
fn file_mode(_file: &Path) -> u32 {
    0o600
}

/// The absolute path of `command` on PATH, or `None`.
pub fn on_path(env: &Env, platform: Platform, command: &str) -> Option<PathBuf> {
    let path = env.get("PATH").or_else(|| env.get("Path")).cloned().unwrap_or_default();
    let separator = if platform == Platform::Win32 { ';' } else { ':' };
    let names: Vec<String> = if platform == Platform::Win32 {
        vec![format!("{command}.cmd"), format!("{command}.exe"), command.to_string()]
    } else {
        vec![command.to_string()]
    };
    for dir in path.split(separator).filter(|d| !d.is_empty()) {
        for name in &names {
            let candidate = Path::new(dir).join(name);
            if is_executable(&candidate) {
                return Some(candidate);
            }
        }
    }
    None
}

/// A regular executable file, following symlinks. Does not launch it.
pub fn is_executable(file: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(file) else { return false };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = meta.permissions().mode();
        // Approximates access(X_OK) for the owner, group, or others.
        mode & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// Run an agent's own CLI. A failure carries the first line it printed.
async fn run_tool(context: &AgentEnvironment, command: &str, args: &[String]) -> Result<(), String> {
    let Some(binary) = on_path(&context.env, context.platform, command) else {
        return Err(format!("{command} is not on PATH"));
    };
    let mut child = tokio::process::Command::new(&binary);
    child.args(args).env_clear().envs(&context.env).stdin(std::process::Stdio::null()).kill_on_drop(true);
    let label = format!("{command} {}", args.iter().take(2).cloned().collect::<Vec<_>>().join(" "));
    let output = match tokio::time::timeout(Duration::from_secs(60), child.output()).await {
        Err(_) => return Err(format!("{label} failed: timed out")),
        Ok(Err(error)) => return Err(format!("{label} failed: {error}")),
        Ok(Ok(output)) => output,
    };
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let line = stderr
        .split('\n')
        .find(|l| !l.trim().is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("Command failed: {} {}", binary.display(), args.join(" ")));
    Err(format!("{label} failed: {}", line.trim()))
}

fn tilde(file: &Path, context: &AgentEnvironment) -> String {
    let text = file.to_string_lossy();
    let home = context.home.to_string_lossy();
    match text.strip_prefix(home.as_ref()) {
        Some(rest) => format!("~{rest}"),
        None => text.into_owned(),
    }
}
