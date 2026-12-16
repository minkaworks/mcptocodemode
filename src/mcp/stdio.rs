//! Newline-delimited JSON-RPC over a child's stdio, or over this process's own.

use super::{Channel, Incoming, Transport};
use crate::BoxFuture;
use crate::error::{Error, Result};
use serde_json::Value;
use std::collections::BTreeMap;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::mpsc;

/// The variables a stdio child inherits from this process, as the TypeScript SDK picks them.
pub fn default_environment() -> BTreeMap<String, String> {
    let keys: &[&str] = if cfg!(windows) {
        &[
            "APPDATA",
            "HOMEDRIVE",
            "HOMEPATH",
            "LOCALAPPDATA",
            "PATH",
            "PROCESSOR_ARCHITECTURE",
            "SYSTEMDRIVE",
            "SYSTEMROOT",
            "TEMP",
            "USERNAME",
            "USERPROFILE",
            "PROGRAMFILES",
        ]
    } else {
        &["HOME", "LOGNAME", "PATH", "SHELL", "TERM", "USER"]
    };
    let mut env = BTreeMap::new();
    for key in keys {
        if let Ok(value) = std::env::var(key) {
            if value.starts_with("()") {
                continue;
            }
            env.insert(key.to_string(), value);
        }
    }
    env
}

/// Writes lines from a queue, so concurrent senders never interleave.
fn spawn_writer<W: AsyncWrite + Unpin + Send + 'static>(mut writer: W) -> mpsc::UnboundedSender<Option<Value>> {
    let (tx, mut rx) = mpsc::unbounded_channel::<Option<Value>>();
    tokio::spawn(async move {
        while let Some(item) = rx.recv().await {
            let Some(message) = item else { break };
            let mut line = message.to_string();
            line.push('\n');
            if writer.write_all(line.as_bytes()).await.is_err() || writer.flush().await.is_err() {
                break;
            }
        }
        let _ = writer.shutdown().await;
    });
    tx
}

fn spawn_reader<R: AsyncRead + Unpin + Send + 'static>(reader: R, incoming: mpsc::UnboundedSender<Incoming>) {
    tokio::spawn(async move {
        let mut lines = BufReader::new(reader).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let trimmed = line.trim_end_matches('\r');
            if trimmed.trim().is_empty() {
                continue;
            }
            // A line that is not JSON is skipped, as the SDK does.
            if let Ok(message) = serde_json::from_str::<Value>(trimmed) {
                let _ = incoming.send(Incoming::Message(message));
            }
        }
        let _ = incoming.send(Incoming::Closed(super::peer::CONNECTION_CLOSED.into()));
    });
}

struct ChildTransport {
    writer: Mutex<Option<mpsc::UnboundedSender<Option<Value>>>>,
    child: tokio::sync::Mutex<Option<Child>>,
}

impl Transport for ChildTransport {
    fn send(&self, message: Value) -> BoxFuture<'_, Result<()>> {
        let result = match self.writer.lock().unwrap().as_ref() {
            Some(tx) => tx.send(Some(message)).map_err(|_| Error::new("Not connected")),
            None => Err(Error::new("Not connected")),
        };
        Box::pin(async move { result })
    }

    fn close(&self) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            // End stdin, give the server two seconds, then SIGTERM, then kill.
            if let Some(tx) = self.writer.lock().unwrap().take() {
                let _ = tx.send(None);
            }
            let Some(mut child) = self.child.lock().await.take() else { return };
            if tokio::time::timeout(Duration::from_secs(2), child.wait()).await.is_ok() {
                return;
            }
            terminate(&child);
            if tokio::time::timeout(Duration::from_secs(2), child.wait()).await.is_ok() {
                return;
            }
            let _ = child.kill().await;
        })
    }
}

#[cfg(unix)]
fn terminate(child: &Child) {
    if let Some(pid) = child.id() {
        // SAFETY: sending a signal to a child we spawned and have not reaped.
        unsafe {
            libc::kill(pid as i32, libc::SIGTERM);
        }
    }
}

#[cfg(not(unix))]
fn terminate(_child: &Child) {}

pub struct ChildOptions {
    pub command: String,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub cwd: Option<String>,
}

/// Launch a server and talk to it over its stdin and stdout. Its stderr goes to ours.
pub fn spawn_child(options: ChildOptions) -> Result<Channel> {
    let (program, args) = resolve_program(&options.command, &options.args, &options.env);
    let mut command = Command::new(&program);
    command
        .args(&args)
        .env_clear()
        .envs(&options.env)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .kill_on_drop(true);
    if let Some(cwd) = &options.cwd {
        command.current_dir(cwd);
    }
    #[cfg(windows)]
    {
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let mut child = command.spawn().map_err(|error| Error::new(spawn_message(&options.command, &error)))?;
    let stdin = child.stdin.take().ok_or_else(|| Error::new("no stdin"))?;
    let stdout = child.stdout.take().ok_or_else(|| Error::new("no stdout"))?;
    let (tx, rx) = mpsc::unbounded_channel();
    spawn_reader(stdout, tx);
    let writer = spawn_writer(stdin);
    Ok(Channel {
        transport: Arc::new(ChildTransport { writer: Mutex::new(Some(writer)), child: tokio::sync::Mutex::new(Some(child)) }),
        incoming: rx,
    })
}

fn spawn_message(command: &str, error: &std::io::Error) -> String {
    match error.kind() {
        std::io::ErrorKind::NotFound => format!("spawn {command} ENOENT"),
        std::io::ErrorKind::PermissionDenied => format!("spawn {command} EACCES"),
        _ => format!("spawn {command}: {error}"),
    }
}

/// On Windows, find `npx.cmd` for `npx` and run batch files through cmd.exe,
/// as cross-spawn does for the TypeScript SDK. Elsewhere the command is used as is.
fn resolve_program(command: &str, args: &[String], env: &BTreeMap<String, String>) -> (String, Vec<String>) {
    #[cfg(windows)]
    {
        use std::path::Path;
        let path_var = env.iter().find(|(k, _)| k.eq_ignore_ascii_case("PATH")).map(|(_, v)| v.clone()).unwrap_or_default();
        let exts: Vec<String> = std::env::var("PATHEXT")
            .unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".into())
            .split(';')
            .filter(|e| !e.is_empty())
            .map(|e| e.to_lowercase())
            .collect();
        let has_ext = Path::new(command).extension().is_some();
        let has_dir = command.contains('\\') || command.contains('/');
        let mut found: Option<String> = None;
        let candidates = |base: &Path| -> Option<String> {
            if has_ext && base.is_file() {
                return Some(base.to_string_lossy().into_owned());
            }
            for ext in &exts {
                let candidate = base.with_extension(ext.trim_start_matches('.'));
                if candidate.is_file() {
                    return Some(candidate.to_string_lossy().into_owned());
                }
            }
            None
        };
        if has_dir {
            found = candidates(Path::new(command));
        } else {
            for dir in path_var.split(';').filter(|d| !d.is_empty()) {
                if let Some(hit) = candidates(&Path::new(dir).join(command)) {
                    found = Some(hit);
                    break;
                }
            }
        }
        if let Some(program) = found {
            let lower = program.to_lowercase();
            if lower.ends_with(".cmd") || lower.ends_with(".bat") {
                let mut all = vec!["/d".to_string(), "/s".to_string(), "/c".to_string(), program];
                all.extend(args.iter().cloned());
                return ("cmd.exe".into(), all);
            }
            return (program, args.to_vec());
        }
        (command.to_string(), args.to_vec())
    }
    #[cfg(not(windows))]
    {
        let _ = env;
        (command.to_string(), args.to_vec())
    }
}

struct StdoutTransport {
    writer: Mutex<Option<mpsc::UnboundedSender<Option<Value>>>>,
}

impl Transport for StdoutTransport {
    fn send(&self, message: Value) -> BoxFuture<'_, Result<()>> {
        let result = match self.writer.lock().unwrap().as_ref() {
            Some(tx) => tx.send(Some(message)).map_err(|_| Error::new("Not connected")),
            None => Err(Error::new("Not connected")),
        };
        Box::pin(async move { result })
    }

    fn close(&self) -> BoxFuture<'_, ()> {
        if let Some(tx) = self.writer.lock().unwrap().take() {
            let _ = tx.send(None);
        }
        Box::pin(async {})
    }
}

/// This process's stdin and stdout, for `serve`.
pub fn own_stdio() -> Channel {
    let (tx, rx) = mpsc::unbounded_channel();
    spawn_reader(tokio::io::stdin(), tx);
    let writer = spawn_writer(tokio::io::stdout());
    Channel { transport: Arc::new(StdoutTransport { writer: Mutex::new(Some(writer)) }), incoming: rx }
}
