//! `setup`: add MCPtoCodeMode to the coding agents on this machine, or take it
//! out again. Shows what will change and asks before changing anything.

use crate::agents::{AGENT_SERVER_NAME, AgentEnvironment, AgentTarget, detect_agents, on_path};
use crate::ui::{self, Choice, Spinner, bold, cyan, dim, green, inverse};
use std::io::IsTerminal;
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Launch {
    /// This binary, by absolute path.
    Installed,
    /// `npx -y mcptocodemode`, the npm package.
    Npx,
}

#[derive(Debug, Clone, Default)]
pub struct SetupOptions {
    /// Agent ids to use instead of asking.
    pub agents: Option<Vec<String>>,
    /// Use every detected agent and the defaults without asking.
    pub yes: bool,
    pub remove: bool,
    pub read_only: Option<bool>,
    pub registry: Option<bool>,
    pub launch: Option<Launch>,
    pub dry_run: bool,
    /// False when there is no terminal to ask in. Detected when unset.
    pub interactive: Option<bool>,
    /// The binary agents should start. This process's own path when unset.
    pub binary: Option<PathBuf>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SetupResult {
    pub changed: Vec<String>,
    pub failed: Vec<String>,
}

fn plural(n: usize) -> &'static str {
    if n == 1 { "" } else { "s" }
}

pub async fn run_setup(context: &AgentEnvironment, options: SetupOptions) -> SetupResult {
    let interactive = options.interactive.unwrap_or_else(|| std::io::stdin().is_terminal() && std::io::stdout().is_terminal());
    let ask = interactive && !options.yes;
    ui::intro(&inverse(&bold(if options.remove { " mcptocodemode setup --remove " } else { " mcptocodemode setup " })));

    let looking = Spinner::start("Looking for coding agents");
    let all = detect_agents(context);
    let found: Vec<AgentTarget> = all.into_iter().filter(|a| if options.remove { a.added } else { a.detected }).collect();
    let names: Vec<&str> = found.iter().map(|a| a.name.as_str()).collect();
    looking.stop(&if !found.is_empty() {
        let what = if options.remove { "with MCPtoCodeMode".to_string() } else { format!("coding agent{}", plural(found.len())) };
        format!("Found {} {what}: {}", found.len(), names.join(", "))
    } else if options.remove {
        "No agent has MCPtoCodeMode".into()
    } else {
        "No coding agents found".into()
    });
    if found.is_empty() {
        if !options.remove {
            ui::note("Add it by hand", &manual_snippet());
        }
        ui::outro("Nothing changed.");
        return SetupResult::default();
    }

    let Some(chosen) = choose_agents(&found, &options, ask) else { return cancelled() };

    let mut command = String::new();
    let mut args: Vec<String> = Vec::new();
    if !options.remove {
        let Some((read_only, registry)) = choose_features(&options, ask) else { return cancelled() };
        let mut argv = launch_command(context, &options);
        argv.push("serve".into());
        if read_only {
            argv.push("--read-only".into());
        }
        if registry {
            argv.push("--registry".into());
        }
        command = argv.remove(0);
        args = argv;
    }

    let mut lines = Vec::new();
    if !options.remove {
        let full: Vec<String> = std::iter::once(command.clone()).chain(args.iter().cloned()).collect();
        lines.push(format!("{}  {}", dim("Runs"), cyan(&full.join(" "))));
        lines.push(String::new());
    }
    for agent in &chosen {
        let update = if !options.remove && agent.added { dim("  (updates it)") } else { String::new() };
        lines.push(format!("{} {}{update}", bold(&format!("{:<15}", agent.name)), dim(&agent.where_)));
    }
    let title = if options.remove { "Will remove it from".to_string() } else { format!("Will add \"{AGENT_SERVER_NAME}\" to") };
    ui::note(&title, &lines.join("\n"));
    if options.dry_run {
        ui::outro("Dry run. Nothing changed.");
        return SetupResult::default();
    }
    if ask {
        let message = if options.remove {
            format!("Remove MCPtoCodeMode from {} agent{}?", chosen.len(), plural(chosen.len()))
        } else {
            format!("Add MCPtoCodeMode to {} agent{}?", chosen.len(), plural(chosen.len()))
        };
        if ui::confirm(&message) != Some(true) {
            return cancelled();
        }
    } else if !interactive && !options.yes {
        ui::outro("No terminal to confirm in. Run it in a terminal, or pass --yes.");
        return SetupResult::default();
    }

    let mut result = SetupResult::default();
    for agent in &chosen {
        let progress = Spinner::start(&format!("{} {}", if options.remove { "Removing from" } else { "Adding to" }, agent.name));
        let outcome = if options.remove { agent.remove().await } else { agent.add(&command, &args).await };
        match outcome {
            Ok(()) => {
                result.changed.push(agent.id.clone());
                progress.stop(&format!("{} {}  {}", green("✓"), agent.name, dim(&agent.method)));
            }
            Err(error) => {
                result.failed.push(agent.id.clone());
                progress.error(&format!("{}: {error}", agent.name));
            }
        }
    }

    if !options.remove && !result.changed.is_empty() {
        ui::note(
            "Next",
            &[
                "Restart those agents to load it.".to_string(),
                "Setup keeps your existing servers enabled. To expose only three tools,".into(),
                "keep upstreams in a separate config and point serve --config at it;".into(),
                "then remove their direct entries from the agent after verifying cm list.".into(),
                String::new(),
                format!("{}            {}", cyan("cm demo"), dim("try a local comparison without an API key")),
                format!("{}          {}", cyan("cm doctor"), dim("check config without starting servers")),
                format!("{}   {}", cyan("cm find postgres"), dim("find a server in the MCP registry")),
                format!("{}      {}", cyan("cm add <name>"), dim("install one")),
                format!("{}  {}", cyan("cm login <server>"), dim("sign in to a remote server")),
                format!("{}            {}", cyan("cm list"), dim("see what the model can call")),
            ]
            .join("\n"),
        );
    }
    let changed = result.changed.len();
    ui::outro(&if !result.failed.is_empty() {
        format!("{} failed, {changed} done.", result.failed.len())
    } else if options.remove {
        format!("Removed from {changed} agent{}.", plural(changed))
    } else {
        format!("MCPtoCodeMode is in {changed} agent{}.", plural(changed))
    });
    result
}

fn choose_agents(found: &[AgentTarget], options: &SetupOptions, ask: bool) -> Option<Vec<AgentTarget>> {
    if let Some(wanted) = &options.agents {
        let unknown: Vec<&str> = wanted.iter().filter(|id| !found.iter().any(|a| &a.id == *id)).map(String::as_str).collect();
        if !unknown.is_empty() {
            let known: Vec<&str> = found.iter().map(|a| a.id.as_str()).collect();
            ui::warn(&format!("Not found here: {}. Known: {}", unknown.join(", "), known.join(", ")));
        }
        return Some(found.iter().filter(|a| wanted.contains(&a.id)).cloned().collect());
    }
    if !ask {
        return Some(found.to_vec());
    }
    let choices: Vec<Choice> = found
        .iter()
        .map(|agent| Choice {
            value: agent.id.clone(),
            label: agent.name.clone(),
            hint: if !options.remove && agent.added {
                format!("{} · already added, will update", agent.where_)
            } else {
                agent.where_.clone()
            },
        })
        .collect();
    let initial: Vec<String> = found.iter().map(|a| a.id.clone()).collect();
    let message = if options.remove { "Remove it from which agents?" } else { "Where should MCPtoCodeMode be added?" };
    let picked = ui::choose_many(message, &choices, &initial, true)?;
    Some(found.iter().filter(|a| picked.contains(&a.id)).cloned().collect())
}

fn choose_features(options: &SetupOptions, ask: bool) -> Option<(bool, bool)> {
    if !ask || options.read_only.is_some() || options.registry.is_some() {
        return Some((options.read_only.unwrap_or(false), options.registry.unwrap_or(false)));
    }
    let picked = ui::choose_many(
        "Turn on any of these?",
        &[
            Choice {
                value: "readOnly".into(),
                label: "Read-only mode".into(),
                hint: "refuses tools that write, so agents can run code without asking".into(),
            },
            Choice {
                value: "registry".into(),
                label: "Registry".into(),
                hint: "the model can find and install servers, after you confirm each one".into(),
            },
        ],
        &[],
        false,
    )?;
    Some((picked.iter().any(|p| p == "readOnly"), picked.iter().any(|p| p == "registry")))
}

/// The command and leading args agents run. The installed binary by default:
/// it starts in milliseconds and needs no network. `--npx` keeps the npm package.
fn launch_command(context: &AgentEnvironment, options: &SetupOptions) -> Vec<String> {
    if options.launch == Some(Launch::Npx) {
        let npx = on_path(&context.env, context.platform, "npx").map(|p| p.to_string_lossy().into_owned()).unwrap_or("npx".into());
        return vec![npx, "-y".into(), "mcptocodemode".into()];
    }
    vec![installed_command(context, options.binary.clone()).to_string_lossy().into_owned()]
}

/// The absolute path agents should start: the `mcptocodemode` on PATH when it
/// is this binary, otherwise this binary's own path. Absolute, since agents
/// started from a dock or a menu often have a shorter PATH than a terminal.
fn installed_command(context: &AgentEnvironment, binary: Option<PathBuf>) -> PathBuf {
    let own = binary.or_else(|| std::env::current_exe().ok()).unwrap_or_else(|| PathBuf::from("mcptocodemode"));
    if let Some(on_disk) = on_path(&context.env, context.platform, "mcptocodemode") {
        let same = match (std::fs::canonicalize(&on_disk), std::fs::canonicalize(&own)) {
            (Ok(a), Ok(b)) => a == b,
            _ => false,
        };
        if same {
            return on_disk;
        }
    }
    own
}

fn cancelled() -> SetupResult {
    ui::cancel("Nothing changed.");
    SetupResult::default()
}

fn manual_snippet() -> String {
    let command = std::env::current_exe().map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|_| "mcptocodemode".into());
    crate::jsstr::pretty(&serde_json::json!({ "mcpServers": { AGENT_SERVER_NAME: { "command": command, "args": ["serve"] } } }))
}
