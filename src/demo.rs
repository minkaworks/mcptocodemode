//! `demo`: real MCP calls against a synthetic mailbox, once as plain tool
//! calls and once as one execute. No model, config, network, or disk access.

use crate::catalog::catalog_from_servers;
use crate::codemode::{CodeMode, CodeModeOptions, RawDispatcher};
use crate::fixtures::{SimpleServer, SimpleTool, ToolHandler};
use crate::mcp::client::Client;
use crate::mcp::memory::linked_pair;
use crate::types::{ListedTool, shared};
use crate::upstream::{call_upstream_tool, list_all_tools};
use base64::Engine;
use serde_json::{Map, Value, json};
use std::sync::{Arc, OnceLock};
use std::time::Instant;

// Thread n (1 to 30) is unread when n is divisible by 3 and has an attachment
// when n is divisible by 7. Pages hold 10 threads. Attachments are
// deterministic synthetic bytes with a PNG header.
const THREADS: usize = 30;
const PAGE: usize = 10;
const SNIPPET_CHARS: usize = 600;
const BODY_CHARS: usize = 8_000;
const IMAGE_BYTES: usize = 150_000;

const FILLER: &str =
    "Quarterly numbers attached. The vendor confirmed the shipment window and asked us to sign off on the revised invoice before Friday. ";

fn repeat_to(chars: usize) -> String {
    FILLER.repeat(chars.div_ceil(FILLER.len()))[..chars].to_string()
}

fn thread_id(n: usize) -> String {
    format!("t{n:02}")
}

fn thread(n: usize) -> Value {
    json!({
        "id": thread_id(n),
        "subject": format!("Order update {n}"),
        "from": format!("vendor{}@example.com", n % 4),
        "unread": n % 3 == 0,
        "hasAttachment": n % 7 == 0,
        "snippet": repeat_to(SNIPPET_CHARS),
    })
}

/// A PNG signature followed by deterministic bytes, as base64.
pub fn attachment_base64() -> &'static str {
    static DATA: OnceLock<String> = OnceLock::new();
    DATA.get_or_init(|| {
        let mut bytes = vec![0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];
        bytes.extend((0..IMAGE_BYTES - 8).map(|i| ((i * 31) % 251) as u8));
        base64::engine::general_purpose::STANDARD.encode(bytes)
    })
}

/// What a correct run of the mail task returns.
pub fn mail_expected() -> Value {
    let unread: Vec<Value> = (1..=THREADS).map(thread).filter(|t| t["unread"] == true).collect();
    let target = unread.iter().find(|t| t["hasAttachment"] == true).expect("fixture has an unread attachment");
    json!({ "unread": unread.len(), "thread": target["id"], "indexed": { "bytes": IMAGE_BYTES, "mimeType": "image/png" } })
}

fn structured(value: Value) -> Value {
    json!({ "structuredContent": value, "content": [{ "type": "text", "text": value.to_string() }] })
}

fn sync_handler<F>(f: F) -> ToolHandler
where
    F: Fn(Map<String, Value>) -> Value + Send + Sync + 'static,
{
    let f = Arc::new(f);
    Arc::new(move |args| {
        let f = f.clone();
        Box::pin(async move { f(args) })
    })
}

pub fn mail_server() -> SimpleServer {
    let thread_shape = json!({
        "type": "object",
        "properties": {
            "id": { "type": "string" }, "subject": { "type": "string" }, "from": { "type": "string" },
            "unread": { "type": "boolean" }, "hasAttachment": { "type": "boolean" }, "snippet": { "type": "string" }
        },
        "required": ["id", "subject", "from", "unread", "hasAttachment", "snippet"]
    });
    SimpleServer::new("mail", "0")
        .tool(SimpleTool {
            name: "search_threads".into(),
            description: "Search mail threads. Returns one page of threads and nextPageToken when there are more.".into(),
            properties: json!({ "query": { "type": "string" }, "pageToken": { "type": "string" } }),
            required: vec!["query".into()],
            output_schema: Some(json!({
                "type": "object",
                "properties": { "threads": { "type": "array", "items": thread_shape }, "nextPageToken": { "type": "string" } },
                "required": ["threads"]
            })),
            annotations: None,
            handler: sync_handler(|args| {
                let page =
                    args.get("pageToken").and_then(Value::as_str).and_then(|t| t.replace("page-", "").parse::<usize>().ok()).unwrap_or(1);
                let start = (page - 1) * PAGE;
                let threads: Vec<Value> = (start + 1..=start + PAGE).filter(|n| *n <= THREADS).map(thread).collect();
                let mut value = Map::new();
                value.insert("threads".into(), Value::Array(threads));
                if start + PAGE < THREADS {
                    value.insert("nextPageToken".into(), format!("page-{}", page + 1).into());
                }
                structured(Value::Object(value))
            }),
        })
        .tool(SimpleTool {
            name: "get_message".into(),
            description: "Read the newest message of a thread: headers, the full body, and its attachments.".into(),
            properties: json!({ "id": { "type": "string" } }),
            required: vec!["id".into()],
            output_schema: Some(json!({
                "type": "object",
                "properties": {
                    "id": { "type": "string" }, "subject": { "type": "string" }, "body": { "type": "string" },
                    "attachments": { "type": "array", "items": { "type": "object", "properties": {
                        "id": { "type": "string" }, "filename": { "type": "string" }, "mimeType": { "type": "string" }
                    }, "required": ["id", "filename", "mimeType"] } }
                },
                "required": ["id", "subject", "body", "attachments"]
            })),
            annotations: None,
            handler: sync_handler(|args| {
                let id = args.get("id").and_then(Value::as_str).unwrap_or_default().to_string();
                let n: usize = id.get(1..).and_then(|s| s.parse().ok()).unwrap_or(0);
                let attachments = if n % 7 == 0 {
                    json!([{ "id": format!("att-{id}"), "filename": "invoice.png", "mimeType": "image/png" }])
                } else {
                    json!([])
                };
                structured(json!({
                    "id": id,
                    "subject": format!("Order update {n}"),
                    "body": repeat_to(BODY_CHARS),
                    "attachments": attachments,
                }))
            }),
        })
        .tool(SimpleTool {
            name: "get_attachment".into(),
            description: "Download one attachment. Returns it as an image content block.".into(),
            properties: json!({ "id": { "type": "string" } }),
            required: vec!["id".into()],
            output_schema: None,
            annotations: None,
            handler: sync_handler(|_| json!({ "content": [{ "type": "image", "data": attachment_base64(), "mimeType": "image/png" }] })),
        })
        .tool(SimpleTool {
            name: "index_attachment".into(),
            description: "Index a file for search. Pass the file as base64. Returns its size and detected type.".into(),
            properties: json!({ "file": { "type": "string", "description": "Base64 file contents." } }),
            required: vec!["file".into()],
            output_schema: Some(json!({
                "type": "object",
                "properties": { "bytes": { "type": "number" }, "mimeType": { "type": "string" } },
                "required": ["bytes", "mimeType"]
            })),
            annotations: None,
            handler: sync_handler(|args| {
                let file = args.get("file").and_then(Value::as_str).unwrap_or_default();
                let bytes = base64::engine::general_purpose::STANDARD.decode(file).unwrap_or_default();
                let png = bytes.starts_with(&[0x89, 0x50, 0x4e, 0x47]);
                structured(json!({ "bytes": bytes.len(), "mimeType": if png { "image/png" } else { "application/octet-stream" } }))
            }),
        })
}

/// The program a model would write for the mail task in one execute.
pub const MAIL_PROGRAM: &str = r#"let pageToken;
const threads = [];
do {
  const page = await mail.search_threads({ query: "in:inbox", pageToken });
  threads.push(...page.threads);
  pageToken = page.nextPageToken;
} while (pageToken);
const unread = threads.filter((thread) => thread.unread);
const target = unread.find((thread) => thread.hasAttachment);
const message = await mail.get_message({ id: target.id });
const image = await mail.get_attachment({ id: message.attachments[0].id });
const indexed = await mail.index_attachment({ file: image });
return { unread: unread.length, thread: target.id, indexed };"#;

fn bytes(value: &Value) -> usize {
    value.to_string().len()
}

/// The measurement `demo --json` prints.
pub async fn measure_mail() -> Result<Value, String> {
    let (client_side, server_side) = linked_pair();
    let server = tokio::spawn(crate::mcp::server::serve(server_side, Arc::new(mail_server())));
    let client = Arc::new(Client::connect(client_side, "measure-mail", "0").await.map_err(|e| e.message)?);
    let outcome = measure_with(client.clone()).await;
    client.close().await;
    server.abort();
    outcome
}

async fn measure_with(client: Arc<Client>) -> Result<Value, String> {
    let mut plain: Vec<(String, usize, usize)> = Vec::new();
    let mut call = async |name: &str, args: Value| -> Result<Value, String> {
        let map = args.as_object().cloned().unwrap_or_default();
        let result = client.call_tool(name, &map).await.map_err(|e| e.message)?;
        if result.get("isError") == Some(&Value::Bool(true)) {
            return Err(format!("Plain MCP call {name} failed"));
        }
        plain.push((name.to_string(), bytes(&args), bytes(result.get("content").unwrap_or(&Value::Null))));
        Ok(result)
    };
    let mut threads: Vec<Value> = Vec::new();
    let mut page_token: Option<String> = None;
    loop {
        let mut args = json!({ "query": "in:inbox" });
        if let Some(token) = &page_token {
            args["pageToken"] = token.clone().into();
        }
        let page = call("search_threads", args).await?;
        let page = page.get("structuredContent").cloned().unwrap_or_default();
        threads.extend(page["threads"].as_array().cloned().unwrap_or_default());
        page_token = page.get("nextPageToken").and_then(Value::as_str).map(str::to_string);
        if page_token.is_none() {
            break;
        }
    }
    let unread: Vec<&Value> = threads.iter().filter(|t| t["unread"] == true).collect();
    let target = unread.iter().find(|t| t["hasAttachment"] == true).ok_or("The fixture has no unread attachment")?;
    let message = call("get_message", json!({ "id": target["id"] })).await?;
    let attachment = message.pointer("/structuredContent/attachments/0/id").cloned().ok_or("The message has no attachment")?;
    let image = call("get_attachment", json!({ "id": attachment })).await?;
    let data = image.pointer("/content/0/data").cloned().ok_or("The attachment has no image data")?;
    let indexed = call("index_attachment", json!({ "file": data })).await?;
    let plain_answer = json!({
        "unread": unread.len(),
        "thread": target["id"],
        "indexed": indexed.get("structuredContent").cloned().unwrap_or_default(),
    });

    let listed: Vec<ListedTool> = list_all_tools(&client).await.map_err(|e| e.message)?;
    let catalog = shared(catalog_from_servers(&[("mail", listed)]));
    let dispatch_client = client.clone();
    let dispatcher: RawDispatcher = Arc::new(move |call, blobs| {
        let client = dispatch_client.clone();
        Box::pin(async move { call_upstream_tool(&client, &call.tool, &call.input, 200_000, Some(&blobs)).await.map_err(|e| e.message) })
    });
    let mode = CodeMode::new(catalog, dispatcher, CodeModeOptions::default());
    let started = Instant::now();
    let result = mode.execute(MAIL_PROGRAM, None, true).await;
    let ms = started.elapsed().as_millis() as u64;
    mode.close();
    if !result.ok {
        return Err(format!("Mail execute failed: {}", result.error.clone().unwrap_or_default()));
    }
    let envelope = result.to_json().to_string();
    let mut running = 0;
    let mut reread = 0;
    for (_, argument_bytes, result_bytes) in &plain {
        running += result_bytes + argument_bytes;
        reread += running;
    }
    let expected = mail_expected();
    let answer = result.result.clone().unwrap_or(Value::Null);
    Ok(json!({
        "task": "Count unread threads across 3 pages, then read, download, and index the first unread attachment",
        "plain": {
            "turns": plain.len(),
            "resultBytes": plain.iter().map(|p| p.2).sum::<usize>(),
            "argumentBytes": plain.iter().map(|p| p.1).sum::<usize>(),
            "rereadBytes": reread,
            "calls": plain.iter().map(|(tool, a, r)| json!({ "tool": tool, "argumentBytes": a, "resultBytes": r })).collect::<Vec<_>>(),
            "answer": plain_answer,
            "correct": same_json(&plain_answer, &expected),
        },
        "codeMode": {
            "turns": 1,
            "codeBytes": MAIL_PROGRAM.len(),
            "envelopeBytes": envelope.len(),
            "upstreamCalls": result.call_count(),
            "containsBase64": envelope.contains(&attachment_base64()[..64]),
            "containsBody": envelope.contains("Quarterly numbers attached"),
            "ms": ms,
        },
        "answer": answer,
        "correct": same_json(&answer, &expected),
    }))
}

pub async fn run_demo(json_output: bool) -> Result<String, String> {
    let result = measure_mail().await?;
    let check = |ok: bool, message: &str| if ok { Ok(()) } else { Err(message.to_string()) };
    check(result["plain"]["correct"] == true, "Plain MCP returned the wrong answer")?;
    check(result["correct"] == true, "Code Mode returned the wrong answer")?;
    check(result["plain"]["answer"] == result["answer"], "The two paths disagree")?;
    check(
        result["codeMode"]["upstreamCalls"].as_u64() == result["plain"]["calls"].as_array().map(|c| c.len() as u64),
        "The paths must perform the same upstream calls",
    )?;
    check(result["codeMode"]["containsBase64"] == false, "Attachment bytes escaped into the answer")?;
    check(result["codeMode"]["containsBody"] == false, "The message body escaped into the answer")?;
    if json_output {
        return Ok(format!("{}\n", crate::jsstr::pretty(&result)));
    }
    let rows = [
        ("Result bytes returned", result["plain"]["resultBytes"].clone(), result["codeMode"]["envelopeBytes"].clone()),
        (
            "Upstream tool calls",
            json!(result["plain"]["calls"].as_array().map(|c| c.len()).unwrap_or(0)),
            result["codeMode"]["upstreamCalls"].clone(),
        ),
    ];
    let mut lines = vec![
        "MCPtoCodeMode: try it without an API key".to_string(),
        String::new(),
        "Synthetic mailbox: 30 threads, 3 pages, one 150 KB attachment.".into(),
        "Count unread threads and pass the first unread attachment to an indexer.".into(),
        String::new(),
        format!("{:28}{:>14}{:>14}", "", "Plain MCP", "Code Mode"),
    ];
    for (label, plain, code) in rows {
        lines.push(format!("{label:28}{:>14}{:>14}", plain.to_string(), code.to_string()));
    }
    lines.extend([
        String::new(),
        format!("Both answers verified: {}", result["answer"]),
        "The attachment stays in the host; the sandbox passes a handle between tools.".into(),
        String::new(),
        "UTF-8 JSON bytes, not tokens, cost, or model accuracy. Code Mode includes".into(),
        "its full execute envelope; plain MCP counts the returned content blocks.".into(),
        "Discovery and input bytes are excluded from this table. No model ran.".into(),
        "Use --json for the call breakdown, input bytes, and timing.".into(),
        String::new(),
    ]);
    Ok(lines.join("\n"))
}

/// Equal as serialized text, key order included, as the TypeScript check compared them.
fn same_json(a: &Value, b: &Value) -> bool {
    serde_json::to_string(a).ok() == serde_json::to_string(b).ok()
}
