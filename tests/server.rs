//! Port of server.test.ts: the three-tool MCP surface over an in-memory pair.

mod common;

use mcptocodemode::codemode::CodeModeOptions;
use mcptocodemode::install::InstallRequest;
use mcptocodemode::mcp::client::{Client, RequestHandler};
use mcptocodemode::mcp::memory::linked_pair;
use mcptocodemode::mcp::server::{Session, serve};
use mcptocodemode::registry::{InstallKind, InstallOption, Publisher, RegistryServer};
use mcptocodemode::server::{CodeModeServer, CodeModeServerOptions, confirm_install};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex, OnceLock};

async fn connect(server: CodeModeServer, capabilities: Value, handler: Option<RequestHandler>) -> Client {
    let (client_side, server_side) = linked_pair();
    tokio::spawn(serve(server_side, Arc::new(server)));
    Client::connect_with(client_side, "test", "0", capabilities, handler).await.unwrap()
}

async fn call(client: &Client, name: &str, arguments: Value) -> Value {
    let Value::Object(arguments) = arguments else { panic!("arguments must be an object") };
    client.call_tool(name, &arguments).await.unwrap()
}

fn text(result: &Value) -> String {
    result["content"]
        .as_array()
        .and_then(|blocks| blocks.iter().find(|b| b["type"] == "text"))
        .and_then(|b| b["text"].as_str())
        .unwrap_or_default()
        .to_string()
}

async fn tools(client: &Client) -> Vec<Value> {
    client.request("tools/list", None).await.unwrap()["tools"].as_array().unwrap().clone()
}

#[tokio::test]
async fn exposes_only_search_describe_and_execute() {
    let catalog = common::catalog(vec![(
        "gmail",
        json!([
            { "name": "search", "description": "Search email.", "inputSchema": { "type": "object", "required": ["query"], "properties": { "query": { "type": "string" } } } },
            { "name": "list_labels", "description": "List labels.", "inputSchema": { "type": "object", "properties": {} } },
        ]),
    )]);
    let mode = Arc::new(common::mode(
        catalog,
        |call| {
            Box::pin(
                async move { Ok(if call.method == "list_labels" { json!([{ "id": "INBOX" }, { "id": "Label_1" }]) } else { json!([]) }) },
            )
        },
        CodeModeOptions::default(),
    ));
    let client = connect(CodeModeServer::new(mode.clone(), None, CodeModeServerOptions::default()), json!({}), None).await;

    let listed = tools(&client).await;
    let mut names: Vec<&str> = listed.iter().map(|t| t["name"].as_str().unwrap()).collect();
    names.sort();
    assert_eq!(names, ["describe", "execute", "search"]);
    let tool = |name: &str| listed.iter().find(|t| t["name"] == name).unwrap().clone();
    assert_eq!(tool("search")["annotations"]["readOnlyHint"], true);
    assert_eq!(tool("describe")["annotations"]["readOnlyHint"], true);
    let execute = tool("execute");
    assert_eq!(execute["annotations"]["readOnlyHint"], false);
    assert_eq!(execute["annotations"]["destructiveHint"], true);
    let description = execute["description"].as_str().unwrap();
    assert!(description.contains("state"));
    assert!(description.contains("codemode.search"));
    assert!(execute["inputSchema"]["properties"].get("reset").is_some());
    // The three definitions stay small however many servers connect.
    let definitions: Vec<Value> =
        listed.iter().map(|t| json!({ "name": t["name"], "description": t["description"], "inputSchema": t["inputSchema"] })).collect();
    assert!(json!(definitions).to_string().len() < 4_000);

    // With a read-only policy, execute is announced as read-only so clients can approve it.
    let read_only = CodeModeServer::new(mode.clone(), None, CodeModeServerOptions { read_only: true, registry: false });
    let ro_client = connect(read_only, json!({}), None).await;
    let ro_listed = tools(&ro_client).await;
    let ro_execute = ro_listed.iter().find(|t| t["name"] == "execute").unwrap();
    assert_eq!(ro_execute["annotations"]["readOnlyHint"], true);
    assert_eq!(ro_execute["annotations"]["destructiveHint"], false);
    assert!(ro_execute["description"].as_str().unwrap().contains("read-only"));
    ro_client.close().await;

    let found = call(&client, "search", json!({ "query": "labels" })).await;
    assert!(found.to_string().contains("list_labels"));
    let described = call(&client, "describe", json!({ "target": "gmail.list_labels" })).await;
    assert!(text(&described).contains("gmail.list_labels"));
    let executed =
        call(&client, "execute", json!({ "code": "const labels = await gmail.list_labels();\nreturn labels.map((label) => label.id);" }))
            .await;
    let body: Value = serde_json::from_str(&text(&executed)).unwrap();
    assert_eq!(body["ok"], true);
    assert_eq!(body["result"], json!(["INBOX", "Label_1"]));
    client.close().await;
    mode.close();
}

fn notes_request() -> InstallRequest {
    let option = InstallOption {
        kind: InstallKind::Npm,
        display: "npx -y @acme/notes".into(),
        needs: vec![],
        optional: vec![],
        build: Arc::new(|name, _| common::fixture(name, "tiny")),
    };
    InstallRequest {
        server: RegistryServer {
            name: "io.github.acme/notes".into(),
            description: String::new(),
            version: "1.0.0".into(),
            repository: None,
            publisher: Publisher::Owner,
            install: vec![option.clone()],
        },
        option,
        local_name: "notes".into(),
        message: "Install io.github.acme/notes?".into(),
    }
}

#[tokio::test]
async fn lists_available_servers_in_search_and_confirms_an_install_through_elicitation() {
    let options = CodeModeOptions {
        discover: Some(Arc::new(|query| {
            Box::pin(async move { Ok(vec![json!({ "name": format!("io.github.acme/{query}"), "ready": true })]) })
        })),
        ..Default::default()
    };
    let mode = Arc::new(common::mode(common::catalog(vec![]), |_| Box::pin(async { Ok(Value::Null) }), options));
    let registry = CodeModeServerOptions { read_only: false, registry: true };

    let prompts: Arc<Mutex<Vec<String>>> = Arc::default();
    let answer = Arc::new(Mutex::new(true));
    let (record, current) = (prompts.clone(), answer.clone());
    let handler: RequestHandler = Arc::new(move |method, params| {
        assert_eq!(method, "elicitation/create");
        record.lock().unwrap().push(params["message"].as_str().unwrap_or_default().to_string());
        let install = *current.lock().unwrap();
        Box::pin(async move { Ok(json!({ "action": "accept", "content": { "install": install } })) })
    });
    let slot: Arc<OnceLock<Arc<Session>>> = Arc::default();
    let server = CodeModeServer::new(mode.clone(), None, registry.clone()).with_session_slot(slot.clone());
    let client = connect(server, json!({ "elicitation": {} }), Some(handler)).await;

    let found: Value = serde_json::from_str(&text(&call(&client, "search", json!({ "query": "notes" })).await)).unwrap();
    assert_eq!(found["available"], json!([{ "name": "io.github.acme/notes", "ready": true }]));
    let listed = tools(&client).await;
    let execute = listed.iter().find(|t| t["name"] == "execute").unwrap();
    assert!(execute["description"].as_str().unwrap().contains("codemode.install"));

    let session = slot.get().unwrap().clone();
    let request = notes_request();
    assert!(confirm_install(&session, &request).await.unwrap());
    *answer.lock().unwrap() = false;
    assert!(!confirm_install(&session, &request).await.unwrap());
    assert_eq!(*prompts.lock().unwrap(), ["Install io.github.acme/notes?", "Install io.github.acme/notes?"]);
    client.close().await;

    // A client that cannot ask gets the terminal command instead.
    let silent_slot: Arc<OnceLock<Arc<Session>>> = Arc::default();
    let silent = CodeModeServer::new(mode.clone(), None, registry).with_session_slot(silent_slot.clone());
    let plain = connect(silent, json!({}), None).await;
    let _ = tools(&plain).await;
    let error = confirm_install(silent_slot.get().unwrap(), &request).await.unwrap_err();
    assert!(error.contains("mcptocodemode add io.github.acme/notes"), "{error}");
    plain.close().await;
    mode.close();
}
