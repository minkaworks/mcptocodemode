//! Port of agents.test.ts: fake agent CLIs on PATH record their arguments.
#![cfg(unix)]

use mcptocodemode::agents::{AgentEnvironment, detect_agents};
use mcptocodemode::config::Env;
use mcptocodemode::discover::Platform;
use mcptocodemode::setup::{Launch, SetupOptions, SetupResult, run_setup};
use serde_json::{Value, json};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

struct Machine {
    _root: tempfile::TempDir,
    home: PathBuf,
    log: PathBuf,
    context: AgentEnvironment,
}

impl Machine {
    fn new(tools: &[&str]) -> Machine {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let bin = root.path().join("bin");
        let log = root.path().join("calls.log");
        fs::create_dir_all(&bin).unwrap();
        fs::create_dir_all(home.join(".cursor")).unwrap();
        for tool in tools {
            let file = bin.join(tool);
            fs::write(&file, format!("#!/bin/sh\necho \"{tool} $*\" >> \"{}\"\n", log.display())).unwrap();
            fs::set_permissions(&file, fs::Permissions::from_mode(0o755)).unwrap();
        }
        let env: Env = [("PATH".to_string(), format!("{}:/usr/bin:/bin", bin.display())), ("HOME".to_string(), home.display().to_string())]
            .into_iter()
            .collect();
        let context = AgentEnvironment { home: home.clone(), env, platform: Platform::Linux };
        Machine { _root: root, home, log, context }
    }

    fn calls(&self) -> Vec<String> {
        fs::read_to_string(&self.log).unwrap_or_default().lines().filter(|l| !l.is_empty()).map(str::to_string).collect()
    }

    async fn setup(&self, options: SetupOptions) -> SetupResult {
        run_setup(&self.context, SetupOptions { interactive: Some(false), ..options }).await
    }

    fn read(&self, relative: &str) -> Value {
        serde_json::from_str(&fs::read_to_string(self.home.join(relative)).unwrap()).unwrap()
    }
}

fn keys(value: &Value) -> Vec<String> {
    value.as_object().unwrap().keys().cloned().collect()
}

fn ids(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| s.to_string()).collect()
}

#[test]
fn detects_agents_by_their_cli_or_config_directory_and_knows_which_already_have_codemode() {
    let machine = Machine::new(&["claude", "codex"]);
    fs::write(machine.home.join(".cursor/mcp.json"), r#"{"mcpServers":{"codemode":{"command":"x"}}}"#).unwrap();
    let agents = detect_agents(&machine.context);
    let detected: Vec<&str> = agents.iter().filter(|a| a.detected).map(|a| a.id.as_str()).collect();
    assert_eq!(detected, ["claude-code", "codex", "cursor"]);
    let by_id = |id: &str| agents.iter().find(|a| a.id == id).unwrap();
    assert!(by_id("cursor").added);
    assert!(!by_id("claude-code").added);
}

#[tokio::test]
async fn adds_through_each_agents_own_command_edits_cursor_with_a_backup_and_removes_again() {
    let machine = Machine::new(&["claude", "codex", "grok", "pi", "opencode"]);
    fs::write(machine.home.join(".cursor/mcp.json"), r#"{"mcpServers":{"other":{"command":"keep"}}}"#).unwrap();
    let result = machine.setup(SetupOptions { yes: true, launch: Some(Launch::Npx), read_only: Some(true), ..Default::default() }).await;
    assert!(result.failed.is_empty(), "{result:?}");
    assert_eq!(result.changed, ids(&["claude-code", "codex", "cursor", "grok", "opencode", "pi"]));

    let recorded = machine.calls();
    let line = |tool: &str| recorded.iter().find(|l| l.starts_with(&format!("{tool} "))).cloned().unwrap();
    let claude = line("claude");
    assert!(
        claude.starts_with("claude mcp add -s user codemode -- ") && claude.ends_with("npx -y mcptocodemode serve --read-only"),
        "{claude}"
    );
    assert!(line("codex").starts_with("codex mcp add codemode -- "));
    let grok = line("grok");
    let rest = grok.strip_prefix("grok mcp add codemode ").unwrap();
    let (command, tail) = rest.split_once(' ').unwrap();
    assert!(command.ends_with("npx") && tail == "-- -y mcptocodemode serve --read-only", "{grok}");
    assert!(line("pi").ends_with("npx -y mcptocodemode serve --read-only"));
    assert!(line("opencode").starts_with("opencode mcp add --global codemode -- "));

    let cursor = machine.read(".cursor/mcp.json");
    assert_eq!(keys(&cursor["mcpServers"]), ["other", "codemode"]);
    assert_eq!(cursor["mcpServers"]["codemode"]["args"], json!(["-y", "mcptocodemode", "serve", "--read-only"]));
    assert_eq!(machine.read(".cursor/mcp.json.mcptocodemode.bak"), json!({ "mcpServers": { "other": { "command": "keep" } } }));

    let removed = machine.setup(SetupOptions { yes: true, remove: true, agents: Some(ids(&["cursor"])), ..Default::default() }).await;
    assert_eq!(removed.changed, ids(&["cursor"]));
    assert_eq!(keys(&machine.read(".cursor/mcp.json")["mcpServers"]), ["other"]);
}

#[tokio::test]
async fn only_touches_the_agents_asked_for_changes_nothing_on_a_dry_run_and_refuses_a_commented_file() {
    let machine = Machine::new(&["claude", "opencode"]);
    let dry = machine.setup(SetupOptions { yes: true, dry_run: true, ..Default::default() }).await;
    assert!(dry.changed.is_empty());
    assert!(machine.calls().is_empty());

    let one = machine
        .setup(SetupOptions { yes: true, agents: Some(ids(&["claude-code"])), launch: Some(Launch::Npx), ..Default::default() })
        .await;
    assert_eq!(one.changed, ids(&["claude-code"]));
    assert!(machine.calls().iter().all(|l| l.starts_with("claude ")));

    let opencode = machine.home.join(".config/opencode");
    fs::create_dir_all(&opencode).unwrap();
    fs::write(
        opencode.join("opencode.jsonc"),
        "{\n  // mine\n  \"mcp\": { \"codemode\": { \"type\": \"local\", \"command\": [\"x\"] } }\n}\n",
    )
    .unwrap();
    let removal = machine.setup(SetupOptions { yes: true, remove: true, agents: Some(ids(&["opencode"])), ..Default::default() }).await;
    assert_eq!(removal.failed, ids(&["opencode"]));
    assert!(fs::read_to_string(opencode.join("opencode.jsonc")).unwrap().contains("// mine"));
}

#[tokio::test]
async fn removes_the_opencode_2_entry_under_mcp_servers() {
    let machine = Machine::new(&["opencode"]);
    let opencode = machine.home.join(".config/opencode");
    fs::create_dir_all(&opencode).unwrap();
    fs::write(opencode.join("opencode.json"), r#"{"mcp":{"servers":{"codemode":{"type":"local","command":["mcptocodemode","serve"]}}}}"#)
        .unwrap();
    let removal = machine.setup(SetupOptions { yes: true, remove: true, agents: Some(ids(&["opencode"])), ..Default::default() }).await;
    assert_eq!(removal.changed, ids(&["opencode"]));
    let config = machine.read(".config/opencode/opencode.json");
    assert!(config["mcp"]["servers"]["codemode"].is_null(), "{config}");
}

#[tokio::test]
async fn removes_opencode_entries_from_both_places_and_keeps_the_other_servers() {
    let machine = Machine::new(&["opencode"]);
    let opencode = machine.home.join(".config/opencode");
    fs::create_dir_all(&opencode).unwrap();
    let ours = json!({ "type": "local", "command": ["mcptocodemode", "serve"] });
    let other = json!({ "type": "local", "command": ["keep"] });
    let before = json!({ "mcp": { "codemode": ours, "old": other, "servers": { "codemode": ours, "new": other } } });
    fs::write(opencode.join("opencode.json"), before.to_string()).unwrap();
    let removal = machine.setup(SetupOptions { yes: true, remove: true, agents: Some(ids(&["opencode"])), ..Default::default() }).await;
    assert_eq!(removal.changed, ids(&["opencode"]));
    assert_eq!(machine.read(".config/opencode/opencode.json"), json!({ "mcp": { "old": other, "servers": { "new": other } } }));
}

#[tokio::test]
async fn finds_an_old_opencode_entry_next_to_mcp_servers_and_an_update_clears_both_places() {
    let machine = Machine::new(&["opencode"]);
    let opencode = machine.home.join(".config/opencode");
    fs::create_dir_all(&opencode).unwrap();
    let ours = json!({ "type": "local", "command": ["mcptocodemode", "serve"] });
    let other = json!({ "type": "local", "command": ["keep"] });
    let after = json!({ "mcp": { "servers": { "new": other } } });
    let options = SetupOptions { yes: true, agents: Some(ids(&["opencode"])), ..Default::default() };

    let old = json!({ "mcp": { "codemode": ours, "servers": { "new": other } } });
    fs::write(opencode.join("opencode.json"), old.to_string()).unwrap();
    let removal = machine.setup(SetupOptions { remove: true, ..options.clone() }).await;
    assert_eq!(removal.changed, ids(&["opencode"]));
    assert_eq!(machine.read(".config/opencode/opencode.json"), after);

    let both = json!({ "mcp": { "codemode": ours, "servers": { "codemode": ours, "new": other } } });
    fs::write(opencode.join("opencode.json"), both.to_string()).unwrap();
    let update = machine.setup(options).await;
    assert_eq!(update.changed, ids(&["opencode"]));
    // The fake CLI adds nothing back, so this is the file `opencode mcp add` starts from.
    assert_eq!(machine.read(".config/opencode/opencode.json"), after);
    assert_eq!(machine.read(".config/opencode/opencode.json.mcptocodemode.bak"), both);
}

#[tokio::test]
async fn does_not_report_success_when_no_opencode_entry_was_removed() {
    let machine = Machine::new(&["opencode"]);
    let opencode = machine.home.join(".config/opencode");
    fs::create_dir_all(&opencode).unwrap();
    // The entry is in the commented file, which setup leaves alone. The plain one has nothing to remove.
    let commented = "{\n  // mine\n  \"mcp\": { \"codemode\": { \"type\": \"local\", \"command\": [\"x\"] } }\n}\n";
    fs::write(opencode.join("opencode.jsonc"), commented).unwrap();
    fs::write(opencode.join("opencode.json"), r#"{"mcp":{"other":{"type":"local","command":["keep"]}}}"#).unwrap();
    let removal = machine.setup(SetupOptions { yes: true, remove: true, agents: Some(ids(&["opencode"])), ..Default::default() }).await;
    assert_eq!(fs::read_to_string(opencode.join("opencode.jsonc")).unwrap(), commented);
    assert!(removal.changed.is_empty(), "{removal:?}");
}

#[tokio::test]
async fn does_nothing_without_a_terminal_unless_told_yes() {
    let machine = Machine::new(&["claude"]);
    let result = machine.setup(SetupOptions::default()).await;
    assert!(result.changed.is_empty());
    assert!(machine.calls().is_empty());
}

#[tokio::test]
async fn launches_the_installed_binary_by_default() {
    let machine = Machine::new(&["claude"]);
    let binary = PathBuf::from("/opt/bin/mcptocodemode");
    let result =
        machine.setup(SetupOptions { yes: true, agents: Some(ids(&["claude-code"])), binary: Some(binary), ..Default::default() }).await;
    assert_eq!(result.changed, ids(&["claude-code"]));
    assert_eq!(machine.calls(), ["claude mcp add -s user codemode -- /opt/bin/mcptocodemode serve"]);
}
