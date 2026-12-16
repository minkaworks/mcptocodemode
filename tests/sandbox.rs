//! Ports of sandbox.test.ts, blobs.test.ts, policy.test.ts, and the sandbox
//! part of protocol.test.ts.

mod common;

use base64::Engine;
use mcptocodemode::blobs::{BlobLimits, BlobStore};
use mcptocodemode::codemode::CodeModeOptions;
use mcptocodemode::policy::read_only_policy;
use mcptocodemode::types::{Calls, ExecuteResult, PartialLimits, SharedCatalog, ToolCall};
use mcptocodemode::upstream::{slim_contents, value_from_tool_result};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use std::time::Duration;

fn notes_catalog() -> SharedCatalog {
    common::catalog(vec![(
        "notes",
        json!([
            { "name": "list", "description": "List notes.", "inputSchema": { "type": "object", "properties": {} } },
            { "name": "get", "description": "Read one note.", "inputSchema": { "type": "object", "required": ["id"], "properties": { "id": { "type": "string" } } } }
        ]),
    )])
}

fn notes() -> Vec<Value> {
    vec![
        json!({ "id": "1", "title": "Buy milk", "body": "Whole milk." }),
        json!({ "id": "2", "title": "Ship codemode", "body": "Three tools." }),
    ]
}

fn notes_dispatch(call: ToolCall) -> mcptocodemode::BoxFuture<'static, Result<Value, String>> {
    Box::pin(async move {
        match call.method.as_str() {
            "list" => Ok(Value::Array(notes().iter().map(|n| json!({ "id": n["id"], "title": n["title"] })).collect())),
            "get" => {
                let id = call.input.get("id").cloned().unwrap_or(Value::Null);
                notes().into_iter().find(|n| n["id"] == id).ok_or_else(|| format!("No note {}", id.as_str().unwrap_or_default()))
            }
            other => Err(format!("Unknown {other}")),
        }
    })
}

fn mode() -> mcptocodemode::codemode::CodeMode {
    common::mode(notes_catalog(), notes_dispatch, CodeModeOptions::default())
}

fn result(r: &ExecuteResult) -> Value {
    r.result.clone().unwrap_or(Value::Null)
}

#[tokio::test]
async fn composes_several_tool_calls_and_returns_only_the_final_value() {
    let r = mode()
        .execute(
            r#"
      const rows = await notes.list();
      const full = [];
      for (const row of rows) full.push(await notes.get({ id: row.id }));
      console.log("loaded", full.length);
      return full.map((note) => note.body);
    "#,
            None,
            false,
        )
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(result(&r), json!(["Whole milk.", "Three tools."]));
    assert_eq!(r.logs, ["loaded 2"]);
    match &r.calls {
        Calls::Summary(items) => {
            let counts: Vec<(&str, u64)> = items.iter().map(|i| (i.1.as_str(), i.2)).collect();
            assert_eq!(counts, [("list", 1), ("get", 2)]);
        }
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn runs_tool_calls_concurrently_and_searches_inside() {
    let m = mode();
    let r = m
        .execute(
            r#"const [a, b] = await Promise.all([notes.get({ id: "1" }), notes.get({ id: "2" })]); return [a.title, b.title];"#,
            None,
            false,
        )
        .await;
    assert_eq!(result(&r), json!(["Buy milk", "Ship codemode"]));
    let r = m
        .execute(
            r#"const found = await codemode.search("read one note");
      const signature = await codemode.describe("notes.get");
      return { method: found.hits[0].method, hasId: signature.includes("id") };"#,
            None,
            false,
        )
        .await;
    assert_eq!(result(&r), json!({ "method": "get", "hasId": true }));
    let r = m.execute("return [typeof process, typeof fetch, typeof require].join(\":\");", None, false).await;
    assert_eq!(result(&r), json!("undefined:undefined:undefined"));
}

#[tokio::test]
async fn returns_a_tool_error_to_the_guest_as_an_error() {
    let m = mode();
    let r = m.execute(r#"return await notes.get({ id: "missing" });"#, None, false).await;
    assert!(!r.ok);
    assert!(r.error.as_deref().unwrap().contains("No note missing"));
    match &r.calls {
        Calls::Trace(items) => assert_eq!((items[0].1.as_str(), items[0].2), ("get", false)),
        other => panic!("{other:?}"),
    }
    let r = m
        .execute(
            r#"try { await notes.get({ id: "missing" }); }
      catch (error) { return { isError: error instanceof Error, message: error.message }; }"#,
            None,
            false,
        )
        .await;
    assert_eq!(result(&r), json!({ "isError": true, "message": "No note missing" }));
}

#[tokio::test]
async fn stops_a_tight_loop_at_the_deadline_and_clears_the_session() {
    let m = mode();
    m.execute("state.n = 1; return null;", None, false).await;
    let r = m.execute("while (true) {}", Some(100), false).await;
    assert!(!r.ok);
    assert_eq!(r.error.as_deref(), Some("Execution timed out. The session was cleared."));
    let r = m.execute(r#"return state.n ?? "empty";"#, None, false).await;
    assert_eq!(result(&r), json!("empty"));
}

#[tokio::test]
async fn stops_after_the_call_budget() {
    let options = CodeModeOptions { limits: PartialLimits { max_calls: Some(2), ..Default::default() }, ..Default::default() };
    let m = common::mode(notes_catalog(), |_| Box::pin(async { Ok(json!([])) }), options);
    let r = m.execute("await notes.list(); await notes.list(); await notes.list(); return \"nope\";", None, false).await;
    assert!(!r.ok);
    assert!(r.error.as_deref().unwrap().contains("2 tool calls"));
}

#[tokio::test]
async fn lets_a_policy_reject_a_call_before_it_runs() {
    let ran = Arc::new(Mutex::new(false));
    let seen = ran.clone();
    let options = CodeModeOptions {
        before_call: Some(Arc::new(|call: &ToolCall| if call.method == "list" { Err("list is blocked".into()) } else { Ok(()) })),
        ..Default::default()
    };
    let m = common::mode(
        notes_catalog(),
        move |_| {
            *seen.lock().unwrap() = true;
            Box::pin(async { Ok(json!([])) })
        },
        options,
    );
    let r = m.execute("return await notes.list();", None, false).await;
    assert!(!r.ok);
    assert!(r.error.as_deref().unwrap().contains("list is blocked"));
    assert!(!*ran.lock().unwrap());
}

#[tokio::test]
async fn accepts_an_iife_a_bare_expression_and_a_body_that_starts_with_a_parenthesis() {
    let m = mode();
    assert_eq!(result(&m.execute("(async () => (await notes.list()).length)()", None, false).await), json!(2));
    assert_eq!(result(&m.execute("(await notes.list()).length", None, false).await), json!(2));
    let body = m.execute("(await notes.list()).forEach(() => {});\nreturn \"body\";", None, false).await;
    assert!(body.ok, "{body:?}");
    assert_eq!(result(&body), json!("body"));
}

#[tokio::test]
async fn survives_a_run_that_ends_while_a_call_is_still_in_flight() {
    let slow = common::mode(
        notes_catalog(),
        |_| {
            Box::pin(async {
                tokio::time::sleep(Duration::from_millis(50)).await;
                Ok(json!([]))
            })
        },
        CodeModeOptions::default(),
    );
    let r = slow.execute("notes.list(); return 1;", None, false).await;
    assert_eq!((r.ok, result(&r)), (true, json!(1)));
    let r = slow.execute(r#"notes.list(); throw new Error("boom");"#, None, false).await;
    assert_eq!((r.ok, r.error.as_deref()), (false, Some("Error: boom")));
    let r = slow.execute("await notes.list(); while (true) {}", Some(20), false).await;
    assert!(!r.ok);
    tokio::time::sleep(Duration::from_millis(80)).await;
    let r = slow.execute(r#"return "still alive";"#, None, false).await;
    assert_eq!(result(&r), json!("still alive"));
}

#[tokio::test]
async fn keeps_state_across_runs_but_not_let_or_const_and_resets() {
    let m = mode();
    let r = m.execute("state.n = 1; let local = 5; globalThis.seen = true; return state.n;", None, false).await;
    assert_eq!(result(&r), json!(1));
    let r = m.execute("state.n += 1; return [state.n, typeof local, seen];", None, false).await;
    assert_eq!(result(&r), json!([2, "undefined", true]));
    let r = m.execute(r#"return state.n ?? "empty";"#, None, true).await;
    assert_eq!(result(&r), json!("empty"));
    m.close();
}

#[tokio::test]
async fn refuses_a_second_execute_while_one_is_running() {
    let gate = Arc::new(tokio::sync::Notify::new());
    let wait = gate.clone();
    let m = Arc::new(common::mode(
        notes_catalog(),
        move |_| {
            let wait = wait.clone();
            Box::pin(async move {
                wait.notified().await;
                Ok(json!([]))
            })
        },
        CodeModeOptions::default(),
    ));
    let first = {
        let m = m.clone();
        tokio::spawn(async move { m.execute("state.ran = true; return await notes.list();", None, false).await })
    };
    tokio::time::sleep(Duration::from_millis(100)).await;
    let second = m.execute(r#"state.ran = "second"; return 2;"#, None, false).await;
    assert_eq!(second.to_json(), json!({ "ok": false, "error": "Another execute is still running.", "logs": [], "calls": [] }));
    gate.notify_one();
    let first = first.await.unwrap();
    assert_eq!((first.ok, result(&first)), (true, json!([])));
    assert_eq!(result(&m.execute("return state.ran;", None, false).await), json!(true));
    m.close();
}

#[tokio::test]
async fn binds_a_server_that_joined_the_catalog_after_the_first_run() {
    let catalog = notes_catalog();
    let m = common::mode(catalog.clone(), notes_dispatch, CodeModeOptions::default());
    assert_eq!(result(&m.execute("return typeof calendar;", None, false).await), json!("undefined"));
    let more = common::catalog(vec![("calendar", json!([{ "name": "today", "inputSchema": { "type": "object", "properties": {} } }]))]);
    catalog.write().unwrap().servers.extend(more.read().unwrap().servers.clone());
    let r = m.execute("return [typeof calendar.today, typeof notes.get];", None, false).await;
    assert_eq!(result(&r), json!(["function", "function"]));
    m.close();
}

#[tokio::test]
async fn refuses_code_over_the_limit_and_reports_memory_exhaustion() {
    let options = CodeModeOptions {
        limits: PartialLimits { max_code_chars: Some(10), memory_bytes: Some(8 * 1024 * 1024), ..Default::default() },
        ..Default::default()
    };
    let m = common::mode(notes_catalog(), notes_dispatch, options);
    let r = m.execute("return 'more than ten';", None, false).await;
    assert_eq!(r.error.as_deref(), Some("Code is 23 characters. The limit is 10."));
    let options =
        CodeModeOptions { limits: PartialLimits { memory_bytes: Some(8 * 1024 * 1024), ..Default::default() }, ..Default::default() };
    let m = common::mode(notes_catalog(), notes_dispatch, options);
    let r = m.execute("const a = []; while (true) a.push('x'.repeat(1000) + a.length);", Some(10_000), false).await;
    assert!(!r.ok);
    assert!(r.error.as_deref().unwrap().ends_with("The session was cleared."), "{r:?}");
    assert!(m.execute("return 1", None, false).await.ok);
}

// protocol.test.ts: resources and prompts from the sandbox.
#[tokio::test]
async fn calls_resources_and_prompts_from_the_sandbox() {
    let catalog = common::catalog(vec![(
        "notes",
        json!([{ "name": "list", "description": "List notes.", "inputSchema": { "type": "object", "properties": {} } }]),
    )]);
    let m = common::mode(
        catalog,
        |call| {
            Box::pin(async move {
                match call.method.as_str() {
                    "resources.read" => Ok(json!({ "uri": call.input["uri"], "text": "hello" })),
                    "prompts.get" => Ok(json!({ "messages": [{ "role": "user", "content": { "type": "text", "text": "Hi" } }] })),
                    other => Err(other.to_string()),
                }
            })
        },
        CodeModeOptions::default(),
    );
    let r = m
        .execute(
            r#"const memo = await notes.resources.read({ uri: "note://1" });
      const prompt = await notes.prompts.get({ name: "summarize" });
      return { memo, prompt };"#,
            None,
            false,
        )
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        result(&r),
        json!({ "memo": { "uri": "note://1", "text": "hello" }, "prompt": { "messages": [{ "role": "user", "content": { "type": "text", "text": "Hi" } }] } })
    );
}

// blobs.test.ts
fn png() -> String {
    let mut bytes = vec![0x89, 0x50, 0x4e, 0x47];
    bytes.extend(std::iter::repeat_n(7u8, 3000));
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

#[tokio::test]
async fn keeps_image_bytes_in_the_host_and_hands_them_to_the_next_tool() {
    let catalog = common::catalog(vec![(
        "mail",
        json!([
            { "name": "get_attachment", "inputSchema": { "type": "object", "properties": { "id": { "type": "string" } } } },
            { "name": "index_attachment", "inputSchema": { "type": "object", "properties": { "file": { "type": "string" } } } }
        ]),
    )]);
    let received: Arc<Mutex<Vec<Value>>> = Arc::default();
    let seen = received.clone();
    let dispatcher: mcptocodemode::codemode::RawDispatcher = Arc::new(move |call, blobs| {
        let seen = seen.clone();
        Box::pin(async move {
            if call.method == "get_attachment" {
                let content = json!({ "content": [{ "type": "image", "data": png(), "mimeType": "image/png" }] });
                return value_from_tool_result(&content, 200_000, Some(&blobs)).map_err(|e| e.message);
            }
            let file = call.input["file"].as_str().unwrap_or_default().to_string();
            seen.lock().unwrap().push(Value::String(file.clone()));
            Ok(json!({ "bytes": base64::engine::general_purpose::STANDARD.decode(file).map(|b| b.len()).unwrap_or(0) }))
        })
    });
    let m = mcptocodemode::codemode::CodeMode::new(catalog, dispatcher, CodeModeOptions::default());
    let peek = m.execute(r#"state.att = await mail.get_attachment({ id: "a1" }); return state.att;"#, None, false).await;
    assert!(peek.ok);
    assert_eq!(result(&peek)["type"], "image");
    assert_eq!(result(&peek)["mimeType"], "image/png");
    assert!(result(&peek)["$handle"].is_string());
    let png_head = &png()[..40];
    assert!(!peek.to_json().to_string().contains(png_head));

    let indexed = m.execute("console.log(state.att); return await mail.index_attachment({ file: state.att });", None, false).await;
    assert_eq!(result(&indexed), json!({ "bytes": 3004 }));
    assert_eq!(*received.lock().unwrap(), vec![Value::String(png())]);
    assert!(!indexed.to_json().to_string().contains(png_head));

    let unknown = m.execute(r#"return await mail.index_attachment({ file: { $handle: "blob_nope" } });"#, None, false).await;
    assert!(!unknown.ok);
    assert!(unknown.error.as_deref().unwrap().contains("Unknown handle \"blob_nope\""));
    assert_eq!(received.lock().unwrap().len(), 1);

    m.execute("return null;", None, true).await;
    assert_eq!(m.blobs.lock().unwrap().len(), 0);
    m.close();
}

#[test]
fn falls_back_to_omitted_past_the_caps_with_no_store_or_with_structured_content() {
    let small = Mutex::new(BlobStore::new(BlobLimits { max_blob_bytes: 1000, max_total_bytes: 5000 }));
    let image = json!({ "content": [{ "type": "image", "data": png(), "mimeType": "image/png" }] });
    assert_eq!(
        value_from_tool_result(&image, 200_000, Some(&small)).unwrap(),
        json!({ "type": "image", "mimeType": "image/png", "omitted": true })
    );
    let audio = json!({ "content": [{ "type": "audio", "data": png(), "mimeType": "audio/wav" }] });
    assert_eq!(value_from_tool_result(&audio, 200_000, None).unwrap()["omitted"], true);
    let structured =
        json!({ "structuredContent": { "ok": true }, "content": [{ "type": "image", "data": png(), "mimeType": "image/png" }] });
    assert_eq!(value_from_tool_result(&structured, 200_000, Some(&Mutex::new(BlobStore::default()))).unwrap(), json!({ "ok": true }));
    let mut capped = BlobStore::new(BlobLimits { max_blob_bytes: 4000, max_total_bytes: 5000 });
    assert!(capped.put(&png(), "image", "image/png").is_some());
    assert!(capped.put(&png(), "image", "image/png").is_none());
}

#[test]
fn turns_a_resource_blob_into_a_handle_under_blob() {
    let store = Mutex::new(BlobStore::default());
    let value = slim_contents(&[json!({ "uri": "file:///a.png", "mimeType": "image/png", "blob": png() })], Some(&store));
    assert_eq!(value["uri"], "file:///a.png");
    let handle = value["blob"]["$handle"].as_str().unwrap().to_string();
    let store = store.into_inner().unwrap();
    assert_eq!(store.get(&handle).unwrap().data, png());
    assert_eq!(store.expand(&json!({ "nested": [{ "$handle": handle, "type": "blob" }] })).unwrap(), json!({ "nested": [png()] }));
    assert_eq!(store.expand(&json!({ "$handle": handle, "uri": "kept" })).unwrap(), json!({ "$handle": handle, "uri": "kept" }));
}

// policy.test.ts
fn files_mode(allow: &[&str]) -> (mcptocodemode::codemode::CodeMode, Arc<Mutex<Vec<String>>>) {
    let empty = json!({ "type": "object", "properties": {} });
    let catalog = common::catalog(vec![(
        "files",
        json!([
            { "name": "read_file", "inputSchema": empty, "annotations": { "readOnlyHint": true } },
            { "name": "delete_file", "inputSchema": empty, "annotations": { "destructiveHint": true } },
            { "name": "touch", "inputSchema": empty }
        ]),
    )]);
    let ran: Arc<Mutex<Vec<String>>> = Arc::default();
    let seen = ran.clone();
    let allow: Vec<String> = allow.iter().map(|s| s.to_string()).collect();
    let options = CodeModeOptions { before_call: Some(read_only_policy(catalog.clone(), &allow)), ..Default::default() };
    let m = common::mode(
        catalog,
        move |call| {
            seen.lock().unwrap().push(call.method.clone());
            Box::pin(async { Ok(json!("done")) })
        },
        options,
    );
    (m, ran)
}

#[tokio::test]
async fn read_only_policy_runs_reads_and_refuses_the_rest() {
    let (m, ran) = files_mode(&[]);
    assert!(m.execute("return await files.read_file();", None, false).await.ok);
    assert!(m.execute("return await files.resources.list();", None, false).await.ok);
    let destructive = m.execute("return await files.delete_file();", None, false).await;
    assert!(!destructive.ok);
    let error = destructive.error.unwrap();
    assert!(error.contains("files.delete_file is not marked read-only"));
    assert!(error.contains("--allow files.delete_file"));
    assert!(!m.execute("return await files.touch();", None, false).await.ok);
    assert_eq!(*ran.lock().unwrap(), ["read_file", "resources.list"]);
    m.close();

    let (one, _) = files_mode(&["files.touch"]);
    assert!(one.execute("return await files.touch();", None, false).await.ok);
    assert!(!one.execute("return await files.delete_file();", None, false).await.ok);
    let (all, _) = files_mode(&["files.*"]);
    assert!(all.execute("return await files.delete_file();", None, false).await.ok);
}
