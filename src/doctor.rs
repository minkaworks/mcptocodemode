//! `doctor`: inspect configuration only. Never launches commands, contacts
//! URLs, or writes files.

use crate::agents::{is_executable, on_path};
use crate::config::{Env, ServerSpec, Transport, merge_servers, parse_config};
use crate::discover::{DiscoverOptions, Platform, discover_config, normalize};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DoctorCheck {
    pub ok: bool,
    pub target: String,
    pub message: String,
}

#[derive(Debug, Clone)]
pub struct DoctorReport {
    pub ok: bool,
    pub files: Vec<String>,
    pub servers: usize,
    pub checks: Vec<DoctorCheck>,
}

impl DoctorReport {
    pub fn to_json(&self) -> Value {
        json!({
            "ok": self.ok,
            "files": self.files,
            "servers": self.servers,
            "checks": self.checks.iter().map(|c| json!({
                "status": if c.ok { "ok" } else { "error" },
                "target": c.target,
                "message": c.message,
            })).collect::<Vec<_>>(),
        })
    }
}

fn error(target: &str, message: &str) -> DoctorCheck {
    DoctorCheck { ok: false, target: target.into(), message: message.into() }
}

fn resolve(base: &Path, part: &str) -> PathBuf {
    let path = Path::new(part);
    normalize(&if path.is_absolute() { path.to_path_buf() } else { base.join(path) })
}

/// `configs` empty means discovery, as `serve` does it.
pub fn diagnose(options: &DiscoverOptions, configs: &[String]) -> DoctorReport {
    let env = &options.env;
    let cwd = &options.cwd;
    let platform = options.platform;
    let mut files: Vec<String> = Vec::new();
    let mut checks: Vec<DoctorCheck> = Vec::new();
    let mut servers: Vec<ServerSpec> = Vec::new();
    let mut file_servers: Vec<(String, Vec<ServerSpec>)> = Vec::new();
    if !configs.is_empty() {
        for file in configs {
            files.push(file.clone());
            match std::fs::read_to_string(resolve(cwd, file)) {
                Ok(text) => {
                    let parsed = parse_config(&text, file, env);
                    // Parser messages can contain excerpts of credentials. Do not forward them.
                    if !parsed.issues.is_empty() {
                        checks.push(error(
                            file,
                            &format!(
                                "Invalid configuration ({} issue(s)). Inspect this file locally; parser excerpts are withheld.",
                                parsed.issues.len()
                            ),
                        ));
                    }
                    file_servers.push((file.clone(), parsed.servers.clone()));
                    servers = merge_servers(servers, parsed.servers);
                }
                Err(_) => checks.push(error(file, "Cannot read this configuration file. Check the path and permissions.")),
            }
        }
    } else {
        let discovered = discover_config(options);
        for file in discovered.files.iter().chain(discovered.warning_files.iter()) {
            if !files.contains(file) {
                files.push(file.clone());
            }
        }
        servers = discovered.servers;
        file_servers = discovered.file_servers;
        for file in &discovered.warning_files {
            checks.push(error(
                file,
                "Could not fully read or parse this configuration. Inspect this file locally; parser excerpts are withheld.",
            ));
        }
    }
    // Each agent starts the wrapper entry in its own file, so check them before
    // the merge by name. Only an absolute command means the same to every agent.
    for (file, entries) in &file_servers {
        for server in entries.iter().filter(|s| is_wrapper(s, cwd)) {
            let command = Path::new(server.command.as_deref().unwrap_or_default());
            if command.is_absolute() && !is_executable(command) {
                let check = error(
                    file,
                    "The command that starts MCPtoCodeMode is missing or not executable. Run mcptocodemode setup again, or fix command in this file.",
                );
                // Discovery reads a file twice when the project is the home directory.
                if !checks.contains(&check) {
                    checks.push(check);
                }
            }
        }
    }
    // A wrapper entry is expected in the agent config; only its upstreams count as servers.
    let upstreams: Vec<ServerSpec> = servers.into_iter().filter(|s| !is_wrapper(s, cwd)).collect();
    if upstreams.is_empty() {
        checks.push(error(
            "configuration",
            "No upstream MCP servers found. Add a server to your agent config, or use --config <file>. Try cm demo without configuration.",
        ));
    }
    for server in &upstreams {
        let target = server.name.as_str();
        let missing = unresolved_variables(server);
        if !missing.is_empty() {
            checks.push(error(
                target,
                &format!(
                    "Unresolved environment variables: {}. Set them in the environment that starts MCPtoCodeMode.",
                    missing.join(", ")
                ),
            ));
        }
        if server.transport == Transport::Stdio {
            let server_cwd = resolve(cwd, server.cwd.as_deref().unwrap_or("."));
            // POSIX spawning searches the system default when PATH is absent, but
            // an explicitly empty PATH searches only the working directory.
            let own_path = server.env.as_ref().and_then(|e| e.iter().find(|(k, _)| k == "PATH").map(|(_, v)| v.clone()));
            let search_path = own_path.or_else(|| env.get("PATH").cloned()).unwrap_or_else(|| {
                if platform == Platform::Win32 { std::env::var("PATH").unwrap_or_default() } else { "/usr/bin:/bin".into() }
            });
            let delimiter = if cfg!(windows) { ';' } else { ':' };
            let resolved: Vec<String> =
                search_path.split(delimiter).map(|entry| resolve(&server_cwd, entry).to_string_lossy().into_owned()).collect();
            let mut launch_env = Env::new();
            launch_env.insert("PATH".into(), resolved.join(&delimiter.to_string()));
            if !server_cwd.is_dir() {
                checks.push(error(target, "The working directory is missing or is not a directory. Fix cwd in this server's config."));
                continue;
            }
            let command = server.command.clone().unwrap_or_default();
            let has_path = command.contains('/') || command.contains('\\');
            let found =
                if has_path { is_executable(&resolve(&server_cwd, &command)) } else { on_path(&launch_env, platform, &command).is_some() };
            checks.push(if found {
                DoctorCheck {
                    ok: true,
                    target: target.into(),
                    message: "Local executable found. Startup and tool access have not been tested.".into(),
                }
            } else {
                error(target, "Local executable not found or not executable. Install it or fix command/PATH in this server's config.")
            });
        } else {
            match url::Url::parse(server.url.as_deref().unwrap_or_default()) {
                Err(_) => checks.push(error(target, "Invalid remote URL. Set an absolute http:// or https:// URL.")),
                Ok(url) if url.scheme() != "http" && url.scheme() != "https" => {
                    checks.push(error(target, "Unsupported remote URL scheme. Use http:// or https://."))
                }
                Ok(_) => checks.push(DoctorCheck {
                    ok: true,
                    target: target.into(),
                    message: "Remote URL is valid. Connectivity and sign-in have not been tested.".into(),
                }),
            }
        }
    }
    DoctorReport { ok: !checks.iter().any(|c| !c.ok), files, servers: upstreams.len(), checks }
}

pub fn format_diagnosis(report: &DoctorReport) -> String {
    let mut lines = vec!["MCPtoCodeMode configuration check".to_string(), String::new()];
    lines.extend(report.files.iter().map(|file| format!("Config: {}", printable(file))));
    lines.push(String::new());
    lines.extend(report.checks.iter().map(|c| format!("{} {}: {}", if c.ok { "OK" } else { "ERROR" }, printable(&c.target), c.message)));
    lines.push(String::new());
    lines.push(format!(
        "{} config file(s), {} upstream server(s). {}",
        report.files.len(),
        report.servers,
        if report.ok { "No configuration blockers found." } else { "Fix the errors above and run doctor again." }
    ));
    lines.push("No servers started, network requests made, or files changed.".into());
    lines.push("To test connections, run cm list. Commands, arguments, URLs, headers, and environment values are omitted here.".into());
    lines.push(String::new());
    lines.join("\n")
}

fn is_name_start(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_'
}

fn is_name_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// Names in `${NAME}`, `${NAME:-default}`, and `{env:NAME}` left in a value.
fn variables_in(value: &str, names: &mut Vec<String>) {
    let chars: Vec<char> = value.chars().collect();
    let read_name = |start: usize| -> Option<(String, usize)> {
        if !chars.get(start).is_some_and(|c| is_name_start(*c)) {
            return None;
        }
        let mut end = start + 1;
        while chars.get(end).is_some_and(|c| is_name_char(*c)) {
            end += 1;
        }
        Some((chars[start..end].iter().collect(), end))
    };
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '$' && chars.get(i + 1) == Some(&'{') {
            if let Some((name, end)) = read_name(i + 2) {
                if chars.get(end) == Some(&'}') {
                    names.push(name);
                    i = end + 1;
                    continue;
                }
                if chars.get(end) == Some(&':') && chars.get(end + 1) == Some(&'-') {
                    let mut close = end + 2;
                    while close < chars.len() && chars[close] != '}' {
                        close += 1;
                    }
                    if close < chars.len() {
                        names.push(name);
                        i = close + 1;
                        continue;
                    }
                }
            }
        } else if chars[i] == '{'
            && chars[i..].starts_with(&['{', 'e', 'n', 'v', ':'])
            && let Some((name, end)) = read_name(i + 5)
            && chars.get(end) == Some(&'}')
        {
            names.push(name);
            i = end + 1;
            continue;
        }
        i += 1;
    }
}

fn unresolved_variables(server: &ServerSpec) -> Vec<String> {
    let mut values: Vec<&str> = Vec::new();
    for value in [&server.command, &server.cwd, &server.url].into_iter().flatten() {
        values.push(value);
    }
    values.extend(server.args.iter().flatten().map(String::as_str));
    values.extend(server.env.iter().flatten().map(|(_, v)| v.as_str()));
    values.extend(server.headers.iter().flatten().map(|(_, v)| v.as_str()));
    let mut names = Vec::new();
    for value in values {
        variables_in(value, &mut names);
    }
    names.sort();
    names.dedup();
    names
}

fn basename(command: &str) -> String {
    let base = command.rsplit(['/', '\\']).next().unwrap_or(command);
    let lower = base.to_lowercase();
    if lower.ends_with(".cmd") || lower.ends_with(".exe") { base[..base.len() - 4].to_string() } else { base.to_string() }
}

/// `mcptocodemode` or `mcptocodemode@<version>`.
fn is_package_arg(arg: &str) -> bool {
    match arg.strip_prefix("mcptocodemode") {
        Some("") => true,
        Some(rest) => rest.strip_prefix('@').is_some_and(|v| !v.is_empty() && !v.contains('/')),
        None => false,
    }
}

fn is_wrapper(server: &ServerSpec, cwd: &Path) -> bool {
    let command = basename(server.command.as_deref().unwrap_or_default());
    let args: Vec<String> = server.args.clone().unwrap_or_default();
    if (command == "mcptocodemode" || command == "cm") && args.first().map(String::as_str) == Some("serve") {
        return true;
    }
    if ["npx", "pnpm", "bunx"].contains(&command.as_str()) && args.iter().any(|a| is_package_arg(a)) && args.iter().any(|a| a == "serve") {
        return true;
    }
    // Also recognize the source-style launch of the TypeScript releases
    // without executing it: the package's entrypoint in any checkout or
    // install, found by real path and the package name beside it.
    if command != "node" && command != "bun" {
        return false;
    }
    let Some(index) = node_script_index(&args) else { return false };
    if args.get(index + 1).map(String::as_str) != Some("serve") {
        return false;
    }
    let Some(entrypoint) = args.get(index).filter(|e| !e.is_empty()) else { return false };
    let script = resolve(&resolve(cwd, server.cwd.as_deref().unwrap_or(".")), entrypoint);
    let Ok(actual) = std::fs::canonicalize(&script) else { return false };
    let Some(root) = actual.parent().and_then(Path::parent) else { return false };
    let Ok(relative) = actual.strip_prefix(root) else { return false };
    let relative: Vec<String> = relative.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
    let relative = relative.join("/");
    if relative != "dist/cli.js" && relative != "src/cli.ts" {
        return false;
    }
    let Ok(text) = std::fs::read_to_string(root.join("package.json")) else { return false };
    serde_json::from_str::<Value>(&text).ok().and_then(|v| v.get("name").and_then(Value::as_str).map(str::to_string))
        == Some("mcptocodemode".into())
}

/// Conservative recognition: unknown options and inline programs need a live connection check.
fn node_script_index(args: &[String]) -> Option<usize> {
    let switches = [
        "--enable-source-maps",
        "--no-enable-source-maps",
        "--no-warnings",
        "--trace-warnings",
        "--trace-deprecation",
        "--no-deprecation",
        "--throw-deprecation",
        "--expose-gc",
        "--preserve-symlinks",
        "--preserve-symlinks-main",
        "--experimental-strip-types",
        "--experimental-transform-types",
        "--inspect",
        "--inspect-brk",
        "--inspect-wait",
    ];
    let valued =
        ["-r", "--require", "--import", "--loader", "--experimental-loader", "-C", "--conditions", "--env-file", "--env-file-if-exists"];
    let mut index = 0;
    while index < args.len() {
        let arg = args[index].as_str();
        if arg == "--" {
            return Some(index + 1);
        }
        if !arg.starts_with('-') {
            return Some(index);
        }
        if switches.contains(&arg) {
            index += 1;
            continue;
        }
        if valued.contains(&arg) {
            index += 2;
            continue;
        }
        if let Some((option, _)) = arg.split_once('=')
            && (switches.contains(&option) || valued.contains(&option))
        {
            index += 1;
            continue;
        }
        return None;
    }
    None
}

fn printable(value: &str) -> String {
    value.chars().map(|c| if (c as u32) < 0x20 || (0x7f..=0x9f).contains(&(c as u32)) { '?' } else { c }).collect()
}
