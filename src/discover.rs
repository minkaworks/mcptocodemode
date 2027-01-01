use crate::config::{Env, ParsedConfig, ServerSpec, merge_servers, parse_config};
use crate::types::{Limits, PartialLimits};
use serde_json::{Map, Value};
use std::path::{Path, PathBuf};

const MAX_CONFIG_BYTES: u64 = 8 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct DiscoverOptions {
    pub cwd: PathBuf,
    pub home: PathBuf,
    pub platform: Platform,
    pub env: Env,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    Darwin,
    Win32,
    Linux,
}

impl Platform {
    pub fn current() -> Self {
        if cfg!(target_os = "macos") {
            Platform::Darwin
        } else if cfg!(windows) {
            Platform::Win32
        } else {
            Platform::Linux
        }
    }
}

impl DiscoverOptions {
    pub fn current() -> Self {
        DiscoverOptions {
            cwd: std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
            home: home_dir(),
            platform: Platform::current(),
            env: crate::config::process_env(),
        }
    }
}

pub fn home_dir() -> PathBuf {
    let var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    std::env::var_os(var).map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."))
}

#[derive(Debug, Clone)]
pub struct DiscoverResult {
    pub servers: Vec<ServerSpec>,
    /// Each file's own servers, before later files replace those with the same name.
    pub file_servers: Vec<(String, Vec<ServerSpec>)>,
    pub limits: Limits,
    pub files: Vec<String>,
    pub warnings: Vec<String>,
    /// Config paths that produced warnings, apart from the warnings' text.
    pub warning_files: Vec<String>,
}

/// Read the MCP configs this machine already has. Launches nothing. Later
/// files replace earlier servers with the same name: project files outrank
/// the home directory, and the working directory outranks the git root.
pub fn discover_config(options: &DiscoverOptions) -> DiscoverResult {
    let candidates = discovery_paths(&options.cwd, &options.home, options.platform, &options.env);
    let claude_json = options.home.join(".claude.json");
    let mut project_keys = vec![path_string(&find_project_root(&options.cwd))];
    let resolved = path_string(&absolute(&options.cwd));
    if !project_keys.contains(&resolved) {
        project_keys.push(resolved);
    }

    let mut files = Vec::new();
    let mut warnings = Vec::new();
    let mut warning_files: Vec<String> = Vec::new();
    let mut servers: Vec<ServerSpec> = Vec::new();
    let mut file_servers = Vec::new();
    let mut limits = PartialLimits::default();

    for candidate in candidates {
        let name = path_string(&candidate);
        let Ok(info) = std::fs::metadata(&candidate) else { continue };
        if !info.is_file() {
            continue;
        }
        if info.len() > MAX_CONFIG_BYTES {
            warnings.push(format!("Skipped {name}: larger than 8 MiB"));
            push_unique(&mut warning_files, &name);
            continue;
        }
        let text = match std::fs::read_to_string(&candidate) {
            Ok(text) => text,
            Err(error) => {
                warnings.push(format!("Skipped {name}: {error}"));
                push_unique(&mut warning_files, &name);
                continue;
            }
        };
        let mut parsed: ParsedConfig = parse_config(&text, &name, &options.env);
        if candidate == claude_json {
            // `claude mcp add` defaults to local scope, stored per project directory.
            let (local, issues) = claude_project_servers(&text, &project_keys, &name, &options.env);
            parsed.servers = merge_servers(parsed.servers, local);
            parsed.issues.extend(issues);
        }
        if !parsed.issues.is_empty() {
            push_unique(&mut warning_files, &name);
        }
        warnings.extend(parsed.issues);
        if parsed.servers.is_empty() && parsed.limits.is_none() {
            continue;
        }
        files.push(name.clone());
        file_servers.push((name, parsed.servers.clone()));
        servers = merge_servers(servers, parsed.servers);
        if let Some(found) = parsed.limits {
            limits.merge(&found);
        }
    }
    DiscoverResult { servers, file_servers, limits: limits.resolve(), files, warnings, warning_files }
}

fn push_unique(list: &mut Vec<String>, item: &str) {
    if !list.iter().any(|x| x == item) {
        list.push(item.to_string());
    }
}

/// Servers Claude Code keeps under `projects["<dir>"].mcpServers` in `~/.claude.json`.
fn claude_project_servers(text: &str, keys: &[String], filename: &str, env: &Env) -> (Vec<ServerSpec>, Vec<String>) {
    let Ok(value) = serde_json::from_str::<Value>(text) else { return (vec![], vec![]) };
    let empty = Map::new();
    let projects = value.get("projects").and_then(Value::as_object).unwrap_or(&empty);
    let mut servers = Vec::new();
    let mut issues = Vec::new();
    for key in keys {
        let Some(map) = projects.get(key).and_then(|p| p.get("mcpServers")).filter(|m| m.is_object()) else { continue };
        let mut wrapper = Map::new();
        wrapper.insert("mcpServers".into(), map.clone());
        let parsed = parse_config(&Value::Object(wrapper).to_string(), &format!("{filename} ({key})"), env);
        servers = merge_servers(servers, parsed.servers);
        issues.extend(parsed.issues);
    }
    (servers, issues)
}

pub fn path_string(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// `path.resolve(p)`: absolute, with `.` and `..` folded, without touching the disk.
pub fn absolute(path: &Path) -> PathBuf {
    let joined = if path.is_absolute() { path.to_path_buf() } else { std::env::current_dir().unwrap_or_default().join(path) };
    normalize(&joined)
}

pub fn normalize(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

pub fn discovery_paths(cwd: &Path, home: &Path, platform: Platform, env: &Env) -> Vec<PathBuf> {
    let config_home = match env.get("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        Some(dir) => PathBuf::from(dir),
        None => home.join(".config"),
    };
    let mut paths = vec![
        home.join(".codex").join("config.toml"),
        claude_desktop_config(home, platform, env),
        home.join(".claude.json"),
        home.join(".cursor").join("mcp.json"),
        home.join(".grok").join("config.toml"),
        home.join(".config").join("opencode").join("opencode.json"),
        home.join(".config").join("opencode").join("opencode.jsonc"),
        home.join(".config").join("mcp").join("mcp.json"),
        home.join(".pi").join("agent").join("mcp.json"),
        // Where `mcptocodemode add` and codemode.install save servers.
        config_home.join("mcptocodemode").join("servers.json"),
    ];
    let root = find_project_root(cwd);
    for dir in from_root_to_cwd(&root, cwd) {
        paths.extend([
            dir.join(".mcp.json"),
            dir.join("mcp.json"),
            dir.join(".cursor").join("mcp.json"),
            dir.join(".vscode").join("mcp.json"),
            dir.join(".grok").join("config.toml"),
            dir.join(".codex").join("config.toml"),
            dir.join("opencode.json"),
            dir.join("opencode.jsonc"),
            dir.join(".pi").join("mcp.json"),
        ]);
    }
    paths.push(absolute(cwd).join("mcptocodemode.config.json"));
    paths
}

fn claude_desktop_config(home: &Path, platform: Platform, env: &Env) -> PathBuf {
    match platform {
        Platform::Darwin => home.join("Library").join("Application Support").join("Claude").join("claude_desktop_config.json"),
        Platform::Win32 => {
            let app_data = env.get("APPDATA").map(PathBuf::from).unwrap_or_else(|| home.join("AppData").join("Roaming"));
            app_data.join("Claude").join("claude_desktop_config.json")
        }
        Platform::Linux => home.join(".config").join("Claude").join("claude_desktop_config.json"),
    }
}

fn find_project_root(cwd: &Path) -> PathBuf {
    let start = absolute(cwd);
    let mut dir = start.clone();
    loop {
        if dir.parent().is_none() {
            break;
        }
        if dir.join(".git").exists() {
            return dir;
        }
        match dir.parent() {
            Some(parent) if parent != dir => dir = parent.to_path_buf(),
            _ => break,
        }
    }
    start
}

fn from_root_to_cwd(root: &Path, cwd: &Path) -> Vec<PathBuf> {
    let start = absolute(root);
    let mut dir = absolute(cwd);
    let mut dirs = Vec::new();
    loop {
        dirs.push(dir.clone());
        if dir == start || dir.parent().is_none() {
            break;
        }
        let parent = dir.parent().unwrap().to_path_buf();
        if parent == dir {
            break;
        }
        dir = parent;
    }
    dirs.reverse();
    dirs
}
