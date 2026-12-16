//! The binary as an MCP server, against the transcript the TypeScript release
//! produced for the same requests (tests/golden/serve_notes.txt).

use serde_json::Value;
use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};

const BIN: &str = env!("CARGO_BIN_EXE_mcptocodemode");

/// Timing varies run to run, and the version is this release's.
fn normalize(line: &str) -> String {
    let mut text = line.to_string();
    for marker in ["\\\"ms\\\": ", "\"ms\":"] {
        let mut out = String::with_capacity(text.len());
        let mut rest = text.as_str();
        while let Some(at) = rest.find(marker) {
            out.push_str(&rest[..at + marker.len()]);
            rest = &rest[at + marker.len()..];
            let digits = rest.chars().take_while(|c| c.is_ascii_digit()).count();
            out.push('N');
            rest = &rest[digits..];
        }
        out.push_str(rest);
        text = out;
    }
    text.replace("\"version\":\"0.6.1\"", &format!("\"version\":\"{}\"", env!("CARGO_PKG_VERSION")))
}

#[test]
fn serve_matches_the_typescript_transcript() {
    let golden = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/golden/serve_notes.txt")).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("notes.json");
    std::fs::write(&config, serde_json::json!({ "mcpServers": { "notes": { "command": BIN, "args": ["demo-upstream"] } } }).to_string())
        .unwrap();
    let mut child = Command::new(BIN)
        .args(["serve", "--config", config.to_str().unwrap()])
        .env("CODEMODE_CACHE", "0")
        .env_remove("MCPTOCODEMODE_DEPTH")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut expected: Vec<String> = Vec::new();
    let mut lines = golden.lines().peekable();
    let mut mismatches = Vec::new();
    while let Some(line) = lines.next() {
        let Some(request) = line.strip_prefix(">>> ") else { continue };
        writeln!(stdin, "{request}").unwrap();
        stdin.flush().unwrap();
        let message: Value = serde_json::from_str(request).unwrap();
        if message.get("id").is_none() {
            continue;
        }
        let want = lines.next().and_then(|l| l.strip_prefix("<<< ")).expect("a response line").to_string();
        let mut got = String::new();
        stdout.read_line(&mut got).unwrap();
        let (want, got) = (normalize(&want), normalize(got.trim_end()));
        if want != got {
            mismatches.push(format!("id {}:\n  want {want}\n  got  {got}", message["id"]));
        }
        expected.push(want);
    }
    drop(stdin);
    let _ = child.wait();
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
    assert!(expected.len() >= 18);
}
