use crate::types::{Limits, PartialLimits};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, HashMap};
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transport {
    Stdio,
    Http,
    Sse,
}

impl Transport {
    pub fn as_str(&self) -> &'static str {
        match self {
            Transport::Stdio => "stdio",
            Transport::Http => "http",
            Transport::Sse => "sse",
        }
    }
}

/// One upstream MCP server, normalized from whatever file it came from.
#[derive(Debug, Clone, PartialEq)]
pub struct ServerSpec {
    pub name: String,
    pub command: Option<String>,
    pub args: Option<Vec<String>>,
    /// Insertion order kept, as in the file.
    pub env: Option<Vec<(String, String)>>,
    pub cwd: Option<String>,
    pub url: Option<String>,
    pub headers: Option<Vec<(String, String)>>,
    pub transport: Transport,
}

impl ServerSpec {
    pub fn stdio(name: &str, command: &str, args: &[&str]) -> Self {
        ServerSpec {
            name: name.into(),
            command: Some(command.into()),
            args: if args.is_empty() { None } else { Some(args.iter().map(|a| a.to_string()).collect()) },
            env: None,
            cwd: None,
            url: None,
            headers: None,
            transport: Transport::Stdio,
        }
    }

    pub fn remote(name: &str, transport: Transport, url: &str) -> Self {
        ServerSpec { name: name.into(), command: None, args: None, env: None, cwd: None, url: Some(url.into()), headers: None, transport }
    }

    pub fn env_map(&self) -> HashMap<String, String> {
        self.env.clone().unwrap_or_default().into_iter().collect()
    }
}

#[derive(Debug, Clone)]
pub struct CodeModeConfig {
    pub servers: Vec<ServerSpec>,
    pub limits: Limits,
}

#[derive(Debug, Clone, Default)]
pub struct ParsedConfig {
    pub servers: Vec<ServerSpec>,
    pub limits: Option<PartialLimits>,
    pub issues: Vec<String>,
}

/// Environment a config expands `${VAR}` from.
pub type Env = BTreeMap<String, String>;

pub fn process_env() -> Env {
    std::env::vars_os().filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?))).collect()
}

const BANNED_NAMES: &[&str] = &["__proto__", "constructor", "prototype"];

/// Read a config: this project's `{ servers: [...] }`, standard
/// `{ mcpServers: {...} }`, OpenCode's `{ mcp: {...} }`, or
/// `[mcp_servers.name]` TOML.
pub fn parse_config(text: &str, filename: &str, env: &Env) -> ParsedConfig {
    let parsed = if config_is_toml(text, filename) { parse_toml(text) } else { parse_json_loose(text) };
    match parsed {
        Ok(value) => config_from_value(&value, filename, env),
        Err(message) => ParsedConfig { issues: vec![format!("Could not parse {filename}: {message}")], ..Default::default() },
    }
}

/// Merge config files. A later file replaces an earlier server with the same name.
pub fn load_configs(paths: &[String], env: &Env) -> Result<CodeModeConfig, String> {
    let mut servers: Vec<ServerSpec> = Vec::new();
    let mut limits = PartialLimits::default();
    let mut problems = Vec::new();
    for path in paths {
        let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {path}", io_message(&e)))?;
        let parsed = parse_config(&text, path, env);
        problems.extend(parsed.issues);
        servers = merge_servers(servers, parsed.servers);
        if let Some(found) = parsed.limits {
            limits.merge(&found);
        }
    }
    if !problems.is_empty() {
        return Err(problems.join("\n"));
    }
    if servers.is_empty() {
        return Err(format!("No MCP servers in {}", paths.join(", ")));
    }
    Ok(CodeModeConfig { servers, limits: limits.resolve() })
}

/// Node-style text for a file error.
pub fn io_message(error: &std::io::Error) -> String {
    match error.kind() {
        std::io::ErrorKind::NotFound => "ENOENT: no such file or directory".into(),
        std::io::ErrorKind::PermissionDenied => "EACCES: permission denied".into(),
        _ => error.to_string(),
    }
}

pub fn merge_servers(base: Vec<ServerSpec>, next: Vec<ServerSpec>) -> Vec<ServerSpec> {
    let mut out = base;
    for server in next {
        if let Some(existing) = out.iter_mut().find(|s| s.name == server.name) {
            *existing = server;
        } else {
            out.push(server);
        }
    }
    out
}

fn config_is_toml(text: &str, filename: &str) -> bool {
    if filename.ends_with(".toml") {
        return true;
    }
    if filename.ends_with(".json") || filename.ends_with(".jsonc") {
        return false;
    }
    !text.trim_start().starts_with('{')
}

fn parse_toml(text: &str) -> Result<Value, String> {
    let table: toml::Table = text.parse().map_err(|e: toml::de::Error| e.message().to_string())?;
    Ok(toml_to_json(toml::Value::Table(table)))
}

fn toml_to_json(value: toml::Value) -> Value {
    match value {
        toml::Value::String(s) => Value::String(s),
        toml::Value::Integer(i) => Value::from(i),
        toml::Value::Float(f) => serde_json::Number::from_f64(f).map(Value::Number).unwrap_or(Value::Null),
        toml::Value::Boolean(b) => Value::Bool(b),
        toml::Value::Datetime(d) => Value::String(d.to_string()),
        toml::Value::Array(items) => Value::Array(items.into_iter().map(toml_to_json).collect()),
        toml::Value::Table(table) => Value::Object(table.into_iter().map(|(k, v)| (k, toml_to_json(v))).collect()),
    }
}

fn config_from_value(value: &Value, filename: &str, env: &Env) -> ParsedConfig {
    let Some(value) = value.as_object() else {
        return ParsedConfig { issues: vec![format!("{filename} must be an object")], ..Default::default() };
    };
    let mut issues = Vec::new();
    let disabled: Vec<&str> = value
        .get("disabled_mcp_servers")
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(Value::as_str).filter(|s| !s.is_empty()).collect())
        .unwrap_or_default();
    let mut raw: Vec<(String, Value)> = Vec::new();
    if let Some(map) = value.get("mcpServers").and_then(Value::as_object) {
        push_map(&mut raw, map);
    }
    if let Some(mcp) = value.get("mcp").and_then(Value::as_object) {
        match mcp.get("servers").and_then(Value::as_object) {
            Some(servers) => push_map(&mut raw, servers),
            None => push_map(&mut raw, mcp),
        }
    }
    collect_servers_field(value.get("servers"), filename, &mut raw, &mut issues);
    if let Some(map) = value.get("mcp_servers").and_then(Value::as_object) {
        push_map(&mut raw, map);
    }

    let mut specs: Vec<ServerSpec> = Vec::new();
    for (name, entry) in raw {
        if BANNED_NAMES.contains(&name.as_str()) {
            issues.push(format!("Server name \"{name}\" in {filename} is not allowed"));
            continue;
        }
        if disabled.contains(&name.as_str()) {
            continue;
        }
        let Some(spec) = normalize_server(&name, &entry, filename, env, &mut issues) else { continue };
        if let Some(existing) = specs.iter_mut().find(|s| s.name == spec.name) {
            *existing = spec;
        } else {
            specs.push(spec);
        }
    }
    let limits = read_limits(value.get("limits"), filename, &mut issues);
    ParsedConfig { servers: specs, limits, issues }
}

fn collect_servers_field(value: Option<&Value>, filename: &str, out: &mut Vec<(String, Value)>, issues: &mut Vec<String>) {
    match value {
        Some(Value::Array(entries)) => {
            for entry in entries {
                match entry.get("name").and_then(Value::as_str) {
                    Some(name) if entry.is_object() && !name.is_empty() => out.push((name.to_string(), entry.clone())),
                    _ => issues.push(format!("{filename} has a server entry without a name")),
                }
            }
        }
        Some(Value::Object(map)) => push_map(out, map),
        _ => {}
    }
}

fn push_map(out: &mut Vec<(String, Value)>, map: &Map<String, Value>) {
    for (name, raw) in map {
        if !name.is_empty() {
            out.push((name.clone(), raw.clone()));
        }
    }
}

fn normalize_server(name: &str, raw: &Value, filename: &str, env: &Env, issues: &mut Vec<String>) -> Option<ServerSpec> {
    let Some(raw) = raw.as_object() else {
        issues.push(format!("Server \"{name}\" in {filename} is not an object"));
        return None;
    };
    if raw.get("enabled") == Some(&Value::Bool(false)) {
        return None;
    }
    // OpenCode writes the command and its arguments as one array.
    let command_parts: Vec<String> = match raw.get("command") {
        Some(value @ Value::Array(_)) => string_array(Some(value), env).unwrap_or_default(),
        _ => vec![],
    };
    let command = if !command_parts.is_empty() { Some(command_parts[0].clone()) } else { optional_string(raw.get("command"), env) };
    let url_value = match raw.get("url") {
        Some(Value::Null) | None => raw.get("httpUrl"),
        some => some,
    };
    let url = optional_string(url_value, env);
    let declared = match raw.get("type") {
        Some(Value::Null) | None => raw.get("transport"),
        some => some,
    };
    let declared = match transport_of(declared) {
        Ok(t) => t,
        Err(error) => {
            issues.push(format!("Server \"{name}\" in {filename}: {error}"));
            return None;
        }
    };
    if command.is_some() && url.is_some() {
        issues.push(format!("Server \"{name}\" in {filename} needs exactly one of \"command\" or \"url\""));
        return None;
    }
    let transport = declared.or(if command.is_some() {
        Some(Transport::Stdio)
    } else if url.is_some() {
        Some(Transport::Http)
    } else {
        None
    });
    let Some(transport) = transport else {
        issues.push(format!("Server \"{name}\" in {filename} needs a command or a url"));
        return None;
    };
    if transport == Transport::Stdio && command.is_none() {
        issues.push(format!("Server \"{name}\" in {filename} uses stdio and needs a command"));
        return None;
    }
    if transport != Transport::Stdio && url.is_none() {
        issues.push(format!("Server \"{name}\" in {filename} uses {} and needs a url", transport.as_str()));
        return None;
    }
    let mut args: Vec<String> = command_parts.iter().skip(1).cloned().collect();
    args.extend(string_array(raw.get("args"), env).unwrap_or_default());
    let env_value = match raw.get("env") {
        Some(Value::Null) | None => raw.get("environment"),
        some => some,
    };
    Some(ServerSpec {
        name: name.into(),
        command,
        args: if args.is_empty() { None } else { Some(args) },
        env: string_record(env_value, env),
        cwd: optional_string(raw.get("cwd"), env),
        url,
        headers: string_record(raw.get("headers"), env),
        transport,
    })
}

fn transport_of(value: Option<&Value>) -> Result<Option<Transport>, String> {
    let Some(value) = value else { return Ok(None) };
    let Some(text) = value.as_str() else { return Err("transport must be a string".into()) };
    match text.to_lowercase().replace('_', "-").as_str() {
        "sse" => Ok(Some(Transport::Sse)),
        "http" | "streamable-http" | "remote" => Ok(Some(Transport::Http)),
        "stdio" | "local" => Ok(Some(Transport::Stdio)),
        _ => Err(format!("unknown transport \"{text}\"")),
    }
}

fn read_limits(value: Option<&Value>, filename: &str, issues: &mut Vec<String>) -> Option<PartialLimits> {
    let value = value?;
    let Some(map) = value.as_object() else {
        issues.push(format!("{filename} limits must be an object"));
        return None;
    };
    let mut limits = PartialLimits::default();
    for key in ["timeoutMs", "memoryBytes", "maxCalls", "maxCodeChars", "maxResultChars"] {
        let Some(item) = map.get(key) else { continue };
        let number = item.as_u64().filter(|n| *n > 0).or_else(|| item.as_f64().filter(|f| f.fract() == 0.0 && *f > 0.0).map(|f| f as u64));
        let Some(number) = number else {
            issues.push(format!("{filename} limits.{key} must be a positive integer"));
            continue;
        };
        match key {
            "timeoutMs" => limits.timeout_ms = Some(number),
            "memoryBytes" => limits.memory_bytes = Some(number),
            "maxCalls" => limits.max_calls = Some(number),
            "maxCodeChars" => limits.max_code_chars = Some(number),
            _ => limits.max_result_chars = Some(number),
        }
    }
    Some(limits)
}

/// Expand `${VAR}`, `${VAR:-default}`, and OpenCode's `{env:VAR}`. Missing names stay literal.
pub fn expand_text(value: &str, env: &Env) -> String {
    let first = replace_dollar(value, env);
    replace_env_braces(&first, env)
}

fn is_name_start(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_'
}

fn is_name_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

fn replace_dollar(value: &str, env: &Env) -> String {
    let mut out = String::new();
    let mut rest = value;
    while let Some(at) = rest.find("${") {
        out.push_str(&rest[..at]);
        let after = &rest[at + 2..];
        if let Some((name_len, fallback, total)) = parse_dollar(after) {
            let name = &after[..name_len];
            match (env.get(name), fallback) {
                (Some(current), _) => out.push_str(current),
                (None, Some(fallback)) => out.push_str(fallback),
                (None, None) => out.push_str(&rest[at..at + 2 + total]),
            }
            rest = &after[total..];
        } else {
            out.push_str("${");
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

/// Name length, fallback, and bytes consumed after `${`.
fn parse_dollar(after: &str) -> Option<(usize, Option<&str>, usize)> {
    let mut chars = after.char_indices();
    let (_, first) = chars.next()?;
    if !is_name_start(first) {
        return None;
    }
    let mut end = first.len_utf8();
    for (index, c) in chars {
        if is_name_char(c) {
            end = index + c.len_utf8();
        } else {
            break;
        }
    }
    let tail = &after[end..];
    if let Some(stripped) = tail.strip_prefix('}') {
        let _ = stripped;
        return Some((end, None, end + 1));
    }
    if let Some(body) = tail.strip_prefix(":-") {
        let close = body.find('}')?;
        return Some((end, Some(&body[..close]), end + 2 + close + 1));
    }
    None
}

fn replace_env_braces(value: &str, env: &Env) -> String {
    let mut out = String::new();
    let mut rest = value;
    while let Some(at) = rest.find("{env:") {
        out.push_str(&rest[..at]);
        let after = &rest[at + 5..];
        let name_end = after.find(|c: char| !is_name_char(c)).unwrap_or(after.len());
        let name = &after[..name_end];
        let valid = name.starts_with(is_name_start) && after[name_end..].starts_with('}');
        if valid {
            match env.get(name) {
                Some(current) => out.push_str(current),
                None => out.push_str(&rest[at..at + 5 + name_end + 1]),
            }
            rest = &after[name_end + 1..];
        } else {
            out.push_str("{env:");
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

fn optional_string(value: Option<&Value>, env: &Env) -> Option<String> {
    let text = value?.as_str()?;
    let expanded = expand_text(text, env).trim().to_string();
    if expanded.is_empty() { None } else { Some(expanded) }
}

fn scalar(value: &Value, env: &Env) -> Option<String> {
    match value {
        Value::String(s) => Some(expand_text(s, env)),
        Value::Number(n) => Some(js_number(n)),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

/// `String(number)` for a JSON number.
pub fn js_number(n: &serde_json::Number) -> String {
    if let Some(f) = n.as_f64()
        && n.is_f64()
        && f.fract() == 0.0
        && f.abs() < 1e21
    {
        return format!("{}", f as i64);
    }
    n.to_string()
}

fn string_array(value: Option<&Value>, env: &Env) -> Option<Vec<String>> {
    match value? {
        Value::String(s) => Some(vec![expand_text(s, env)]),
        Value::Array(items) => Some(items.iter().filter_map(|item| scalar(item, env)).collect()),
        _ => None,
    }
}

fn string_record(value: Option<&Value>, env: &Env) -> Option<Vec<(String, String)>> {
    let map = value?.as_object()?;
    let out: Vec<(String, String)> = map.iter().filter_map(|(k, v)| Some((k.clone(), scalar(v, env)?))).collect();
    if out.is_empty() { None } else { Some(out) }
}

/// `JSON.parse`, then again without comments and trailing commas.
pub fn parse_json_loose(text: &str) -> Result<Value, String> {
    match serde_json::from_str::<Value>(text) {
        Ok(value) => Ok(value),
        Err(first) => serde_json::from_str::<Value>(&strip_json_comments(text)).map_err(|_| first.to_string()),
    }
}

/// First index at or after `start` that is not whitespace or a comment.
fn skip_json_blanks(chars: &[char], mut j: usize) -> usize {
    loop {
        while j < chars.len() && chars[j].is_whitespace() {
            j += 1;
        }
        match chars.get(j) {
            Some('/') if chars.get(j + 1) == Some(&'/') => {
                j += 2;
                while j < chars.len() && chars[j] != '\n' {
                    j += 1;
                }
            }
            Some('/') if chars.get(j + 1) == Some(&'*') => {
                j += 2;
                while j < chars.len() && !(chars[j] == '*' && chars.get(j + 1) == Some(&'/')) {
                    j += 1;
                }
                j += 2;
            }
            _ => return j,
        }
    }
}

fn strip_json_comments(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    let mut in_string = false;
    while i < chars.len() {
        let c = chars[i];
        let next = chars.get(i + 1).copied().unwrap_or('\0');
        if in_string {
            out.push(c);
            if c == '\\' {
                if i + 1 < chars.len() {
                    out.push(next);
                }
                i += 2;
                continue;
            }
            if c == '"' {
                in_string = false;
            }
            i += 1;
            continue;
        }
        if c == '"' {
            in_string = true;
            out.push(c);
            i += 1;
            continue;
        }
        if c == '/' && next == '/' {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }
        if c == '/' && next == '*' {
            i += 2;
            while i < chars.len() && !(chars[i] == '*' && chars.get(i + 1) == Some(&'/')) {
                i += 1;
            }
            i += 2;
            continue;
        }
        if c == ',' && matches!(chars.get(skip_json_blanks(&chars, i + 1)), Some('}') | Some(']')) {
            i += 1;
            continue;
        }
        out.push(c);
        i += 1;
    }
    out
}

/// Read a file into a string, rejecting files that are not UTF-8.
pub fn read_text(path: &Path) -> std::io::Result<String> {
    std::fs::read_to_string(path)
}
