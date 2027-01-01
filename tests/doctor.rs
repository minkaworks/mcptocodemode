//! Port of doctor.test.ts. The binary under test stands in for an executable
//! that must never run.

mod common;

use mcptocodemode::config::Env;
use mcptocodemode::discover::{DiscoverOptions, Platform};
use mcptocodemode::doctor::{DoctorReport, diagnose, format_diagnosis};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};

struct Fixture {
    _dir: tempfile::TempDir,
    root: PathBuf,
    file: PathBuf,
}

fn fixture(value: Value) -> (Fixture, String) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let file = root.join("mcp.json");
    let text = value.to_string();
    fs::write(&file, &text).unwrap();
    (Fixture { _dir: dir, root, file }, text)
}

fn env(pairs: &[(&str, &str)]) -> Env {
    pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
}

fn options(cwd: &Path, home: &Path, env: Env) -> DiscoverOptions {
    DiscoverOptions { cwd: cwd.into(), home: home.into(), platform: Platform::current(), env }
}

fn run(f: &Fixture, env: Env) -> DoctorReport {
    diagnose(&options(&f.root, &f.root.join("home"), env), &[f.file.display().to_string()])
}

fn targets_with_errors(report: &DoctorReport) -> Vec<String> {
    report.checks.iter().filter(|c| !c.ok).map(|c| c.target.clone()).collect()
}

fn output(report: &DoctorReport) -> String {
    report.to_json().to_string() + &format_diagnosis(report)
}

#[test]
fn checks_local_and_remote_configs_without_executing_contacting_writing_or_leaking_values() {
    let (f, text) = fixture(json!({ "mcpServers": {
        "local": { "command": common::BIN, "args": ["-e", "process.exit(123)", "private-argument"], "env": { "TOKEN": "private-env" } },
        "remote": { "url": "https://private-url.invalid/mcp?token=private-query", "headers": { "Authorization": "Bearer private-header" } },
        "codemode": { "command": "npx", "args": ["-y", "mcptocodemode", "serve"] },
    } }));
    let report = run(&f, env(&[]));
    assert!(report.ok, "{:?}", report.checks);
    assert_eq!(report.servers, 2);
    assert!(report.checks.iter().all(|c| c.ok) && report.checks.len() == 2);
    let shown = output(&report);
    for hidden in ["private-argument", "private-env", "private-url", "private-query", "private-header"] {
        assert!(!shown.contains(hidden), "{hidden}");
    }
    assert_eq!(fs::read_to_string(&f.file).unwrap(), text);
    let entries: Vec<_> = fs::read_dir(&f.root).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(entries, ["mcp.json"]);
}

#[test]
fn identifies_missing_variables_across_formats_with_defaults_and_supplied_values_accepted() {
    let (f, _) = fixture(json!({ "mcpServers": {
        "broken": { "url": "https://example.com/mcp", "headers": { "A": "Bearer ${TOKEN}", "B": "{env:OTHER}" } },
        "good": { "url": "https://example.com/mcp", "headers": { "A": "${SUPPLIED}", "B": "${OPTIONAL:-fallback}" } },
    } }));
    let report = run(&f, env(&[("SUPPLIED", "private-value")]));
    assert!(!report.ok);
    let errors: Vec<_> = report.checks.iter().filter(|c| !c.ok).collect();
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0].target, "broken");
    assert!(errors[0].message.contains("OTHER, TOKEN"), "{}", errors[0].message);
    assert!(!report.to_json().to_string().contains("private-value"));
}

#[test]
fn reports_missing_executables_directories_invalid_urls_and_unsupported_schemes() {
    let (f, _) = fixture(json!({ "mcpServers": {
        "missing": { "command": "not-installed" },
        "cwd": { "command": common::BIN, "cwd": "missing-dir" },
        "invalid": { "url": "not-a-url" },
        "scheme": { "url": "file:///private/path" },
    } }));
    let report = run(&f, env(&[("PATH", "")]));
    assert!(!report.ok);
    assert_eq!(targets_with_errors(&report), ["missing", "cwd", "invalid", "scheme"]);
}

#[cfg(unix)]
#[test]
fn uses_server_path_and_cwd_and_refuses_a_directory_in_place_of_a_command() {
    use std::os::unix::fs::PermissionsExt;
    let (f, _) = fixture(json!({ "mcpServers": {
        "good": { "command": "fixture-command", "env": { "PATH": "bin" } },
        "directory": { "command": "./bin" },
        "pathDirectory": { "command": "folder-command", "env": { "PATH": "bin" } },
    } }));
    fs::create_dir_all(f.root.join("bin/folder-command")).unwrap();
    let executable = f.root.join("bin/fixture-command");
    fs::write(&executable, "This file must never run.").unwrap();
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();
    let report = run(&f, env(&[("PATH", "")]));
    let summary: Vec<(bool, &str)> = report.checks.iter().map(|c| (c.ok, c.target.as_str())).collect();
    assert_eq!(summary, [(true, "good"), (false, "directory"), (false, "pathDirectory")]);
}

#[test]
fn withholds_parser_excerpts_and_unreadable_file_errors() {
    let (f, _) = fixture(json!({}));
    fs::write(&f.file, r#"{"token": "private-parser-secret", BROKEN}"#).unwrap();
    let configs = [f.file.display().to_string(), f.root.join("absent.json").display().to_string()];
    let report = diagnose(&options(&f.root, &f.root, env(&[])), &configs);
    assert!(!report.ok);
    assert!(report.checks.iter().any(|c| c.message.contains("Cannot read")));
    assert!(!report.to_json().to_string().contains("private-parser-secret"));
}

#[test]
fn identifies_a_malformed_discovered_file_without_exposing_parser_excerpts() {
    let (f, _) = fixture(json!({ "mcpServers": { "good": { "command": common::BIN } } }));
    let home = f.root.join("home");
    fs::create_dir_all(home.join(".codex")).unwrap();
    let invalid = home.join(".codex/config.toml");
    fs::write(&invalid, "[mcp_servers.bad]\ncommand = \"private-parser-secret\"\nBROKEN").unwrap();
    let report = diagnose(&options(&f.root, &home, env(&[])), &[]);
    assert!(!report.ok);
    let invalid = invalid.display().to_string();
    assert!(report.files.contains(&f.file.display().to_string()) && report.files.contains(&invalid), "{:?}", report.files);
    assert!(report.checks.iter().any(|c| !c.ok && c.target == invalid && c.message.contains("parser excerpts are withheld")));
    let shown = output(&report);
    assert!(shown.contains(&invalid));
    assert!(!shown.contains("private-parser-secret"));
}

#[cfg(unix)]
#[test]
fn uses_the_posix_spawn_default_only_when_path_is_absent() {
    let (f, _) = fixture(json!({ "mcpServers": { "shell": { "command": "sh" } } }));
    assert!(run(&f, env(&[])).ok);
    assert!(!run(&f, env(&[("PATH", "")])).ok);
}

#[test]
fn does_not_count_this_binarys_serve_entry_as_an_upstream() {
    let (f, _) = fixture(json!({ "mcpServers": { "codemode": { "command": common::BIN, "args": ["serve"] } } }));
    let report = run(&f, env(&[]));
    assert!(!report.ok);
    assert_eq!(report.servers, 0);
    assert!(report.checks[0].message.contains("No upstream MCP servers"));
    fs::write(&f.file, json!({ "mcpServers": { "cm": { "command": "cm", "args": ["serve", "--read-only"] } } }).to_string()).unwrap();
    assert_eq!(run(&f, env(&[])).servers, 0);
    fs::write(&f.file, json!({ "mcpServers": { "notes": { "command": common::BIN, "args": ["demo-upstream"] } } }).to_string()).unwrap();
    assert_eq!(run(&f, env(&[])).servers, 1);
    let other = f.root.join("cli.js");
    fs::write(&other, "This is an unrelated server, not Code Mode.").unwrap();
    fs::write(&f.file, json!({ "mcpServers": { "other": { "command": "node", "args": [other, "serve"] } } }).to_string()).unwrap();
    assert_eq!(run(&f, env(&[])).servers, 1);
}

#[test]
fn reports_an_agents_codemode_entry_whose_command_is_missing() {
    let (f, _) = fixture(json!({ "mcpServers": { "good": { "command": common::BIN } } }));
    let home = f.root.join("home");
    fs::create_dir_all(home.join(".cursor")).unwrap();
    let agent = home.join(".cursor/mcp.json");
    let write = |file: &Path, command: &str, args: &[&str]| {
        fs::write(file, json!({ "mcpServers": { "codemode": { "command": command, "args": args } } }).to_string()).unwrap();
    };
    let diagnosed = || diagnose(&options(&f.root, &home, env(&[])), &[]);
    let assert_reported = |case: &str| {
        let report = diagnosed();
        assert!(!report.ok, "{case}: {:?}", report.checks);
        let errors: Vec<_> = report.checks.iter().filter(|c| !c.ok).collect();
        assert_eq!(errors.len(), 1, "{case}: {errors:?}");
        let shown = format!("{}: {}", errors[0].target, errors[0].message);
        assert!(shown.contains(&agent.display().to_string()) && shown.contains("setup"), "{case}: {shown}");
    };

    write(&agent, common::BIN, &["serve"]);
    let working = diagnosed();
    assert!(working.ok && working.checks.len() == 1, "{:?}", working.checks);

    let missing = f.root.join("homebrew/bin/npx").display().to_string();
    write(&agent, &missing, &["-y", "mcptocodemode", "serve"]);
    assert_reported("one agent");
    // Another agent's working entry has the same name, but does not repair this one.
    write(&f.root.join(".mcp.json"), common::BIN, &["serve"]);
    assert_reported("two agents");
}

/// A TypeScript-era checkout of this package, as an older config may still launch it.
fn checkout(root: &Path, package: &str) -> PathBuf {
    let checkout = root.join("checkout");
    fs::create_dir_all(checkout.join("src")).unwrap();
    fs::create_dir_all(checkout.join("dist")).unwrap();
    fs::write(checkout.join("src/cli.ts"), "").unwrap();
    fs::write(checkout.join("dist/cli.js"), "").unwrap();
    fs::write(checkout.join("package.json"), json!({ "name": package }).to_string()).unwrap();
    checkout
}

#[test]
fn recognizes_another_checkout_or_install_of_this_package_but_not_a_lookalike() {
    let (f, _) = fixture(json!({}));
    let checkout = checkout(&f.root, "mcptocodemode");
    for (command, entry) in [("bun", "src/cli.ts"), ("node", "dist/cli.js")] {
        fs::write(
            &f.file,
            json!({ "mcpServers": { "self": { "command": command, "args": [checkout.join(entry), "serve"] } } }).to_string(),
        )
        .unwrap();
        assert_eq!(run(&f, env(&[])).servers, 0, "{entry}");
    }
    fs::write(checkout.join("package.json"), json!({ "name": "something-else" }).to_string()).unwrap();
    fs::write(
        &f.file,
        json!({ "mcpServers": { "other": { "command": "node", "args": [checkout.join("dist/cli.js"), "serve"] } } }).to_string(),
    )
    .unwrap();
    assert_eq!(run(&f, env(&[])).servers, 1);
}

#[test]
fn recognizes_own_node_launches_after_common_flags_without_hiding_inline_or_unrelated_programs() {
    let (f, _) = fixture(json!({}));
    let cli = checkout(&f.root, "mcptocodemode").join("src/cli.ts").display().to_string();
    let own: [&[&str]; 6] = [
        &["--enable-source-maps"],
        &["--no-warnings", "--enable-source-maps"],
        &["--inspect=0"],
        &["--require", "./preload.cjs"],
        &["--import=./preload.mjs"],
        &["--"],
    ];
    let write = |name: &str, flags: &[&str]| {
        let mut args: Vec<String> = flags.iter().map(|s| s.to_string()).collect();
        args.extend([cli.clone(), "serve".into()]);
        fs::write(&f.file, json!({ "mcpServers": { name: { "command": "node", "args": args } } }).to_string()).unwrap();
    };
    for flags in own {
        write("self", flags);
        assert_eq!(run(&f, env(&[])).servers, 0, "{}", flags.join(" "));
    }
    let others: [&[&str]; 3] = [&["--eval", "someInlineProgram"], &["--title"], &["--unknown-option"]];
    for flags in others {
        write("other", flags);
        assert_eq!(run(&f, env(&[])).servers, 1, "{}", flags.join(" "));
    }
}

#[test]
fn discovers_configs_with_the_same_precedence_as_serve_and_handles_an_empty_machine() {
    let (f, _) = fixture(json!({}));
    let home = f.root.join("home");
    let project = f.root.join("project");
    fs::create_dir_all(home.join(".cursor")).unwrap();
    fs::create_dir_all(&project).unwrap();
    fs::write(home.join(".cursor/mcp.json"), json!({ "mcpServers": { "same": { "command": "missing" } } }).to_string()).unwrap();
    fs::write(project.join(".mcp.json"), json!({ "mcpServers": { "same": { "command": common::BIN } } }).to_string()).unwrap();
    let report = diagnose(&options(&project, &home, env(&[])), &[]);
    assert!(report.ok, "{:?}", report.checks);
    assert_eq!(report.servers, 1);
    fs::remove_file(home.join(".cursor/mcp.json")).unwrap();
    fs::remove_file(project.join(".mcp.json")).unwrap();
    let empty = diagnose(&options(&project, &home, env(&[])), &[]);
    assert!(!empty.ok);
    assert!(empty.checks[0].message.contains("No upstream MCP servers"));
}
