//! Remote servers that end a response stream early. The upstream is a small HTTP server that scripts its streams.

mod common;

use mcptocodemode::config::{ServerSpec, Transport};
use mcptocodemode::types::ExecuteResult;
use mcptocodemode::upstream::{PoolOptions, UpstreamPool};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// What the server received: `GET`, a JSON-RPC method, or the name of the tool called.
type Seen = Arc<Mutex<Vec<String>>>;

fn message(id: &Value, result: Value) -> String {
    format!("event: message\ndata: {}\n\n", json!({ "jsonrpc": "2.0", "id": id, "result": result }))
}

fn text(id: &Value, text: &str) -> String {
    message(id, json!({ "content": [{ "type": "text", "text": text }] }))
}

fn start_stream(mut stream: &TcpStream, extra: &str) {
    write!(stream, "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n{extra}\r\n").unwrap();
}

fn accepted(mut stream: &TcpStream) {
    stream.write_all(b"HTTP/1.1 202 Accepted\r\ncontent-length: 0\r\nconnection: close\r\n\r\n").unwrap();
}

/// Wait for the other request of a pair. Gives up after 10 s, so a bug fails the test instead of hanging it.
fn wait_until(ready: impl Fn() -> bool) {
    for _ in 0..1000 {
        if ready() {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Serve on a free port, one thread per connection. With `legacy`, answers go to the GET stream.
fn serve(legacy: bool) -> (ServerSpec, Seen) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/mcp", listener.local_addr().unwrap());
    let seen = Seen::default();
    let log = seen.clone();
    // The GET stream (legacy), and the request whose answer another stream will carry.
    let get: Arc<Mutex<Option<TcpStream>>> = Arc::default();
    let owed: Arc<Mutex<Option<Value>>> = Arc::default();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let (log, get, owed) = (log.clone(), get.clone(), owed.clone());
            std::thread::spawn(move || handle(stream.unwrap(), legacy, &log, &get, &owed));
        }
    });
    (ServerSpec::remote("r", if legacy { Transport::Sse } else { Transport::Http }, &url), seen)
}

fn handle(stream: TcpStream, legacy: bool, seen: &Seen, get: &Mutex<Option<TcpStream>>, owed: &Mutex<Option<Value>>) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let (mut line, mut length, mut first) = (String::new(), 0, String::new());
    while reader.read_line(&mut line).unwrap() > 2 {
        if first.is_empty() {
            first = line.clone();
        }
        if let Some(value) = line.to_lowercase().strip_prefix("content-length:") {
            length = value.trim().parse().unwrap();
        }
        line.clear();
    }
    if first.starts_with("GET") {
        seen.lock().unwrap().push("GET".into());
        start_stream(&stream, "");
        (&stream).write_all(b"event: endpoint\ndata: /messages\n\n").unwrap();
        *get.lock().unwrap() = Some(stream);
        return;
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).unwrap();
    let body: Value = serde_json::from_slice(&body).unwrap();
    let id = &body["id"];
    let method = body["method"].as_str().unwrap();
    let called = body["params"]["name"].as_str().unwrap_or(method);
    seen.lock().unwrap().push(called.into());
    if id.is_null() {
        return accepted(&stream);
    }
    let tools =
        ["ok", "cut", "polled", "aborted", "misrouted", "carrier"].map(|name| json!({ "name": name, "inputSchema": { "type": "object" } }));
    let answer = match called {
        "initialize" => message(
            id,
            json!({ "protocolVersion": body["params"]["protocolVersion"], "capabilities": { "tools": {} }, "serverInfo": { "name": "r", "version": "1" } }),
        ),
        "tools/list" => message(id, json!({ "tools": tools })),
        "ok" => text(id, "fine"),
        "cut" => "event: message\n".into(),
        // A server that wants the client to come back with Last-Event-ID (2025-11-25).
        "polled" => "id: 1\nretry: 1\ndata:\n\n".into(),
        "aborted" => "data: {\"jsonrpc\"".into(),
        "misrouted" => {
            *owed.lock().unwrap() = Some(id.clone());
            // Close only once the other request is here: with no other stream open, the client is right to give up.
            wait_until(|| seen.lock().unwrap().iter().any(|name| name == "carrier"));
            String::new()
        }
        "carrier" => {
            // Answer the other request here, after its own stream is long gone.
            wait_until(|| owed.lock().unwrap().is_some());
            std::thread::sleep(Duration::from_millis(300));
            text(&owed.lock().unwrap().take().unwrap(), "late") + &text(id, "carried")
        }
        other => panic!("unexpected {other}"),
    };
    if legacy {
        accepted(&stream);
        let mut slot = get.lock().unwrap();
        slot.as_ref().unwrap().write_all(answer.as_bytes()).unwrap();
        if called == "cut" {
            *slot = None;
        }
        return;
    }
    // A length the body does not reach makes the end a network error instead of a clean close.
    start_stream(&stream, if called == "aborted" { "content-length: 9999\r\n" } else { "" });
    (&stream).write_all(answer.as_bytes()).unwrap();
}

/// Run `code` after leaving a value in `state`. The run may take 20 s, so one that ends sooner did not time out.
async fn run(legacy: bool, code: &str) -> (ExecuteResult, ExecuteResult, Vec<String>) {
    let (spec, seen) = serve(legacy);
    let pool = UpstreamPool::start(vec![spec], PoolOptions::default());
    pool.ready().await;
    assert!(pool.failures().is_empty(), "{:?}", pool.failures().iter().map(|f| &f.message).collect::<Vec<_>>());
    let mode = common::pool_mode(&pool, 20_000);
    assert!(mode.execute("state.kept = 1; return 1", None, false).await.ok);
    let result = mode.execute(code, Some(20_000), false).await;
    let after = mode.execute("return [state.kept, await r.ok({}).catch(e => e.message)]", Some(20_000), false).await;
    mode.close();
    pool.close().await;
    let seen = seen.lock().unwrap().clone();
    (result, after, seen)
}

fn count(seen: &[String], name: &str) -> usize {
    seen.iter().filter(|s| *s == name).count()
}

#[tokio::test]
async fn a_stream_that_ends_without_the_answer_fails_the_call_and_keeps_the_session() {
    for tool in ["cut", "polled", "aborted"] {
        let (result, after, seen) = run(false, &format!("return await r.{tool}({{}})")).await;
        assert!(!result.ok);
        assert!(result.error.as_deref().unwrap().contains("closed the response stream without an answer"), "{tool}: {result:?}");
        assert_eq!(after.result, Some(json!([1, "fine"])), "{tool}");
        // Sent once, and no GET: this client does not resume a stream.
        assert_eq!((count(&seen, tool), count(&seen, "GET")), (1, 0), "{seen:?}");
    }
}

#[tokio::test]
async fn an_answer_on_another_open_stream_still_arrives() {
    let (result, _, _) = run(false, "const a = r.misrouted({}); const b = r.carrier({}); return [await a, await b]").await;
    assert_eq!(result.result, Some(json!(["late", "carried"])), "{result:?}");
}

#[tokio::test]
async fn losing_a_legacy_sse_stream_fails_the_call_and_the_ones_after_it() {
    let (result, after, seen) = run(true, "return await r.cut({})").await;
    assert!(result.error.as_deref().unwrap().contains("Connection closed"), "{result:?}");
    let after = after.result.unwrap();
    assert_eq!(after[0], json!(1));
    assert!(after[1].as_str().unwrap().contains("Connection closed"), "{after:?}");
    assert_eq!((count(&seen, "cut"), count(&seen, "ok")), (1, 0), "{seen:?}");
}
