//! Port of config.test.ts: config parsing and discovery.

use mcptocodemode::config::{Env, ServerSpec, Transport, load_configs, parse_config};
use mcptocodemode::discover::{DiscoverOptions, Platform, discover_config};
use std::fs;
use std::path::Path;

fn env(pairs: &[(&str, &str)]) -> Env {
    pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
}

fn pairs(list: &[(&str, &str)]) -> Option<Vec<(String, String)>> {
    Some(list.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect())
}

fn names(servers: &[ServerSpec]) -> Vec<String> {
    servers.iter().map(|s| s.name.clone()).collect()
}

fn discover(home: &Path, cwd: &Path) -> mcptocodemode::discover::DiscoverResult {
    discover_config(&DiscoverOptions { cwd: cwd.into(), home: home.into(), platform: Platform::Linux, env: env(&[]) })
}

#[test]
fn reads_mcp_servers_json_sse_and_skips_disabled_servers() {
    let parsed = parse_config(
        r#"{
        // comment, trailing comma
        "mcpServers": {
          "docs": { "type": "sse", "url": "https://example.com/sse", "headers": { "Authorization": "Bearer ${TOKEN:-demo}" } },
          "off": { "command": "nope", "enabled": false },
          "files": { "command": "npx", "args": ["-y", "server"], }
        },
      }"#,
        "mcp.json",
        &env(&[("TOKEN", "s3cret")]),
    );
    assert!(parsed.issues.is_empty(), "{:?}", parsed.issues);
    assert_eq!(names(&parsed.servers), ["docs", "files"]);
    let docs = &parsed.servers[0];
    assert_eq!(docs.transport, Transport::Sse);
    assert_eq!(docs.url.as_deref(), Some("https://example.com/sse"));
    assert_eq!(docs.headers, pairs(&[("Authorization", "Bearer s3cret")]));
    let files = &parsed.servers[1];
    assert_eq!(files.transport, Transport::Stdio);
    assert_eq!(files.command.as_deref(), Some("npx"));
    assert_eq!(files.args, Some(vec!["-y".into(), "server".into()]));
}

#[test]
fn accepts_a_comment_after_a_trailing_comma() {
    let parsed = parse_config(
        r#"{
        "mcpServers": {
          "notes": { "command": "node", "args": ["notes.js"] }, // my notes
          "files": { "command": "node", "args": ["a.js", /* one */] }, /* my files */
        },
        "servers": [
          { "name": "shell", "command": "sh" }, // my shell
        ],
      }"#,
        "a.jsonc",
        &env(&[]),
    );
    assert!(parsed.issues.is_empty(), "{:?}", parsed.issues);
    assert_eq!(names(&parsed.servers), ["notes", "files", "shell"]);
    let notes = &parsed.servers[0];
    assert_eq!(notes.transport, Transport::Stdio);
    assert_eq!(notes.command.as_deref(), Some("node"));
    assert_eq!(notes.args, Some(vec!["notes.js".into()]));
    let files = &parsed.servers[1];
    assert_eq!(files.args, Some(vec!["a.js".into()]));
    assert_eq!(parsed.servers[2].command.as_deref(), Some("sh"));
}

#[test]
fn reads_grok_and_codex_mcp_servers_toml() {
    let parsed = parse_config(
        r#"
disabled_mcp_servers = ["hidden"]

[mcp_servers.notes]
command = "node"
args = ["dist/cli.js", "demo-upstream"]

[mcp_servers.docs]
url = "https://example.com/mcp"
type = "http"

[mcp_servers.docs.headers]
Authorization = "Bearer ${TOKEN:-demo}"

[mcp_servers.off]
command = "nope"
enabled = false

[mcp_servers.hidden]
command = "nope"
"#,
        "config.toml",
        &env(&[]),
    );
    assert!(parsed.issues.is_empty(), "{:?}", parsed.issues);
    let found: Vec<(String, Transport)> = parsed.servers.iter().map(|s| (s.name.clone(), s.transport)).collect();
    assert_eq!(found, [("notes".to_string(), Transport::Stdio), ("docs".to_string(), Transport::Http)]);
    assert_eq!(parsed.servers[1].headers, pairs(&[("Authorization", "Bearer demo")]));
}

#[test]
fn keeps_this_projects_servers_array_and_rejects_a_server_with_both_transports() {
    let text = serde_json::json!({
        "servers": [
            { "name": "notes", "command": "node", "args": ["demo"] },
            { "name": "both", "command": "node", "url": "https://example.com/mcp" },
        ],
        "limits": { "maxCalls": 4 },
    })
    .to_string();
    let parsed = parse_config(&text, "mcptocodemode.config.json", &env(&[]));
    assert_eq!(names(&parsed.servers), ["notes"]);
    let limits = parsed.limits.unwrap();
    assert_eq!(limits.max_calls, Some(4));
    assert_eq!((limits.timeout_ms, limits.memory_bytes, limits.max_code_chars, limits.max_result_chars), (None, None, None, None));
    assert!(parsed.issues[0].contains(r#"exactly one of "command" or "url""#), "{:?}", parsed.issues);
}

#[test]
fn lets_a_later_file_replace_a_server_with_the_same_name() {
    let dir = tempfile::tempdir().unwrap();
    let first = dir.path().join("a.json");
    let second = dir.path().join("b.json");
    fs::write(&first, r#"{"mcpServers":{"notes":{"command":"old"}}}"#).unwrap();
    fs::write(&second, r#"{"servers":[{"name":"notes","command":"new"}]}"#).unwrap();
    let paths = [first.display().to_string(), second.display().to_string()];
    let config = load_configs(&paths, &env(&[])).unwrap();
    let mut expected = ServerSpec::stdio("notes", "new", &[]);
    expected.args = None;
    assert_eq!(config.servers, [expected]);
}

#[test]
fn reads_opencode_local_and_remote_servers_from_jsonc() {
    let parsed = parse_config(
        r#"{
        "$schema": "https://opencode.ai/config.json",
        // OpenCode allows comments
        "mcp": {
          "files": { "type": "local", "command": ["npx", "-y", "server", "${ROOT}"], "environment": { "A": "b" } },
          "docs": { "type": "remote", "url": "https://example.com/mcp", "headers": { "Authorization": "Bearer {env:T}" } },
          "off": { "type": "local", "command": ["nope"], "enabled": false },
        },
      }"#,
        "opencode.jsonc",
        &env(&[("ROOT", "/data"), ("T", "tok")]),
    );
    assert!(parsed.issues.is_empty(), "{:?}", parsed.issues);
    let mut files = ServerSpec::stdio("files", "npx", &["-y", "server", "/data"]);
    files.env = pairs(&[("A", "b")]);
    let mut docs = ServerSpec::remote("docs", Transport::Http, "https://example.com/mcp");
    docs.headers = pairs(&[("Authorization", "Bearer tok")]);
    assert_eq!(parsed.servers, [files, docs]);
}

#[test]
fn merges_home_and_project_configs_without_launching_them() {
    let (home, cwd) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    fs::create_dir_all(home.path().join(".codex")).unwrap();
    fs::create_dir_all(cwd.path().join(".vscode")).unwrap();
    fs::write(home.path().join(".codex/config.toml"), "[mcp_servers.remote]\nurl = \"https://example.com/mcp\"\n").unwrap();
    fs::write(cwd.path().join(".vscode/mcp.json"), r#"{"servers":{"local":{"command":"node","args":["server.js"]}}}"#).unwrap();
    fs::write(cwd.path().join("mcp.json"), "{ this is not json").unwrap();
    let found = discover(home.path(), cwd.path());
    assert_eq!(names(&found.servers), ["remote", "local"]);
    assert!(found.warnings.iter().any(|w| w.contains("mcp.json")), "{:?}", found.warnings);
    assert!(found.files.iter().any(|f| f.ends_with("config.toml")));
    assert!(!format!("{found:?}").contains("Bearer"));
}

#[test]
fn reads_claude_code_servers_stored_for_this_project_in_claude_json() {
    let (home, cwd) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let project = mcptocodemode::discover::path_string(&mcptocodemode::discover::absolute(cwd.path()));
    let file = serde_json::json!({
        "mcpServers": { "user": { "command": "user-server" } },
        "projects": {
            project: { "mcpServers": { "local": { "type": "http", "url": "https://example.com/mcp" } } },
            "/somewhere/else": { "mcpServers": { "other": { "command": "nope" } } },
        },
    });
    fs::write(home.path().join(".claude.json"), file.to_string()).unwrap();
    assert_eq!(names(&discover(home.path(), cwd.path()).servers), ["user", "local"]);
}

#[test]
fn finds_opencode_pi_and_project_codex_configs() {
    let (home, cwd) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    fs::create_dir_all(home.path().join(".config/opencode")).unwrap();
    fs::create_dir_all(home.path().join(".pi/agent")).unwrap();
    fs::create_dir_all(cwd.path().join(".codex")).unwrap();
    fs::write(home.path().join(".config/opencode/opencode.json"), r#"{"mcp":{"oc":{"type":"local","command":["oc-server"]}}}"#).unwrap();
    fs::write(home.path().join(".pi/agent/mcp.json"), r#"{"mcpServers":{"pi":{"command":"pi-server"}}}"#).unwrap();
    fs::write(cwd.path().join(".codex/config.toml"), "[mcp_servers.codex]\ncommand = \"codex-server\"\n").unwrap();
    assert_eq!(names(&discover(home.path(), cwd.path()).servers), ["oc", "pi", "codex"]);
}

#[test]
fn reads_the_servers_mcptocodemode_add_saved() {
    let (home, cwd) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    fs::create_dir_all(home.path().join(".config/mcptocodemode")).unwrap();
    fs::write(
        home.path().join(".config/mcptocodemode/servers.json"),
        r#"{"mcpServers":{"tiny":{"command":"npx","args":["-y","@acme/tiny@1.2.3"],"registry":"io.github.acme/tiny@1.2.3"}}}"#,
    )
    .unwrap();
    assert_eq!(names(&discover(home.path(), cwd.path()).servers), ["tiny"]);
}
