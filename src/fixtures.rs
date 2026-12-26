//! Small MCP servers built in: the `demo-upstream` notes server, the demo's
//! mail server, and the fixtures the tests launch (`test-fixture <name>`).

use crate::BoxFuture;
use crate::mcp::RpcError;
use crate::mcp::server::{Handler, Session, serve};
use serde_json::{Map, Value, json};
use std::sync::Arc;

pub type ToolHandler = Arc<dyn Fn(Map<String, Value>) -> BoxFuture<'static, Value> + Send + Sync>;
pub type ResourceReader = Arc<dyn Fn(String) -> Option<Value> + Send + Sync>;
pub type PromptGetter = Arc<dyn Fn(&str, &Map<String, Value>) -> Option<Value> + Send + Sync>;

pub struct SimpleTool {
    pub name: String,
    pub description: String,
    /// Properties, as JSON Schema. Each listed in `required` must be a string.
    pub properties: Value,
    pub required: Vec<String>,
    pub output_schema: Option<Value>,
    pub annotations: Option<Value>,
    pub handler: ToolHandler,
}

/// A tool server with the wire shapes the TypeScript SDK's `McpServer` produces.
pub struct SimpleServer {
    pub name: String,
    pub version: String,
    pub tools: Vec<SimpleTool>,
    pub resources: Vec<Value>,
    pub read_resource: Option<ResourceReader>,
    pub prompts: Vec<Value>,
    pub get_prompt: Option<PromptGetter>,
}

pub fn text_result(text: String) -> Value {
    json!({ "content": [{ "type": "text", "text": text }] })
}

pub fn tool_error(text: &str) -> Value {
    json!({ "content": [{ "type": "text", "text": text }], "isError": true })
}

impl SimpleServer {
    pub fn new(name: &str, version: &str) -> Self {
        SimpleServer {
            name: name.into(),
            version: version.into(),
            tools: vec![],
            resources: vec![],
            read_resource: None,
            prompts: vec![],
            get_prompt: None,
        }
    }

    pub fn tool(mut self, tool: SimpleTool) -> Self {
        self.tools.push(tool);
        self
    }

    fn list_tools(&self) -> Value {
        let tools: Vec<Value> = self
            .tools
            .iter()
            .map(|tool| {
                let mut schema = Map::new();
                schema.insert("$schema".into(), "http://json-schema.org/draft-07/schema#".into());
                schema.insert("type".into(), "object".into());
                schema.insert("properties".into(), tool.properties.clone());
                if !tool.required.is_empty() {
                    schema.insert("required".into(), json!(tool.required));
                }
                let mut out = Map::new();
                out.insert("name".into(), tool.name.clone().into());
                out.insert("description".into(), tool.description.clone().into());
                out.insert("inputSchema".into(), Value::Object(schema));
                if let Some(output) = &tool.output_schema {
                    out.insert("outputSchema".into(), output.clone());
                }
                if let Some(annotations) = &tool.annotations {
                    out.insert("annotations".into(), annotations.clone());
                }
                out.insert("execution".into(), json!({ "taskSupport": "forbidden" }));
                Value::Object(out)
            })
            .collect();
        json!({ "tools": tools })
    }
}

impl Handler for SimpleServer {
    fn server_info(&self) -> Value {
        json!({ "name": self.name, "version": self.version })
    }

    fn capabilities(&self) -> Value {
        let mut caps = Map::new();
        if !self.tools.is_empty() {
            caps.insert("tools".into(), json!({ "listChanged": true }));
        }
        if !self.resources.is_empty() {
            caps.insert("resources".into(), json!({ "listChanged": true }));
        }
        if !self.prompts.is_empty() {
            caps.insert("prompts".into(), json!({ "listChanged": true }));
        }
        Value::Object(caps)
    }

    fn handle(&self, _session: Arc<Session>, method: String, params: Value) -> BoxFuture<'static, Result<Value, RpcError>> {
        let answer: Result<Value, RpcError> = match method.as_str() {
            "tools/list" if !self.tools.is_empty() => Ok(self.list_tools()),
            "tools/call" if !self.tools.is_empty() => {
                let name = params.get("name").and_then(Value::as_str).unwrap_or_default().to_string();
                let args = params.get("arguments").and_then(Value::as_object).cloned().unwrap_or_default();
                let Some(tool) = self.tools.iter().find(|t| t.name == name) else {
                    return Box::pin(async move { Ok(tool_error(&format!("MCP error -32602: Tool {name} not found"))) });
                };
                let issues: Vec<String> = tool
                    .required
                    .iter()
                    .filter_map(|key| match args.get(key) {
                        Some(Value::String(_)) => None,
                        other => Some(format!(
                            "Invalid input: expected string, received {} at {key}",
                            match other {
                                None => "undefined",
                                Some(Value::Null) => "null",
                                Some(Value::Bool(_)) => "boolean",
                                Some(Value::Number(_)) => "number",
                                Some(Value::Array(_)) => "array",
                                _ => "object",
                            }
                        )),
                    })
                    .collect();
                if !issues.is_empty() {
                    let text =
                        format!("MCP error -32602: Input validation error: Invalid arguments for tool {name}: {}", issues.join("\n"));
                    return Box::pin(async move { Ok(tool_error(&text)) });
                }
                let handler = tool.handler.clone();
                return Box::pin(async move { Ok(handler(args).await) });
            }
            "resources/list" if !self.resources.is_empty() => Ok(json!({ "resources": self.resources })),
            "resources/templates/list" if !self.resources.is_empty() => Ok(json!({ "resourceTemplates": [] })),
            "resources/read" if !self.resources.is_empty() => {
                let uri = params.get("uri").and_then(Value::as_str).unwrap_or_default().to_string();
                match self.read_resource.as_ref().and_then(|read| read(uri.clone())) {
                    Some(value) => Ok(value),
                    None => Err(RpcError::new(-32602, format!("Resource {uri} not found"))),
                }
            }
            "prompts/list" if !self.prompts.is_empty() => Ok(json!({ "prompts": self.prompts })),
            "prompts/get" if !self.prompts.is_empty() => {
                let name = params.get("name").and_then(Value::as_str).unwrap_or_default().to_string();
                let args = params.get("arguments").and_then(Value::as_object).cloned().unwrap_or_default();
                match self.get_prompt.as_ref().and_then(|get| get(&name, &args)) {
                    Some(value) => Ok(value),
                    None => Err(RpcError::new(-32602, format!("Prompt {name} not found"))),
                }
            }
            _ => Err(RpcError::method_not_found()),
        };
        Box::pin(async move { answer })
    }
}

fn handler<F>(f: F) -> ToolHandler
where
    F: Fn(Map<String, Value>) -> Value + Send + Sync + 'static,
{
    let f = Arc::new(f);
    Arc::new(move |args| {
        let f = f.clone();
        Box::pin(async move { f(args) })
    })
}

fn notes() -> Vec<Value> {
    vec![
        json!({ "id": "1", "title": "Buy milk", "body": "Whole milk." }),
        json!({ "id": "2", "title": "Ship codemode", "body": "Three tools, every upstream server." }),
    ]
}

/// The `demo-upstream` server: two notes, one resource, one prompt.
pub fn notes_server() -> SimpleServer {
    let mut server = SimpleServer::new("notes", crate::VERSION)
        .tool(SimpleTool {
            name: "list".into(),
            description: "List notes. Returns id and title.".into(),
            properties: json!({}),
            required: vec![],
            output_schema: None,
            annotations: Some(json!({ "readOnlyHint": true })),
            handler: handler(|_| {
                let rows: Vec<Value> = notes().iter().map(|n| json!({ "id": n["id"], "title": n["title"] })).collect();
                text_result(Value::Array(rows).to_string())
            }),
        })
        .tool(SimpleTool {
            name: "get".into(),
            description: "Read one note by id.".into(),
            properties: json!({ "id": { "type": "string", "description": "Note id from list." } }),
            required: vec!["id".into()],
            output_schema: None,
            annotations: Some(json!({ "readOnlyHint": true })),
            handler: handler(|args| {
                let id = args.get("id").and_then(Value::as_str).unwrap_or_default().to_string();
                match notes().into_iter().find(|n| n["id"] == id.as_str()) {
                    Some(note) => json!({ "structuredContent": note, "content": [{ "type": "text", "text": note.to_string() }] }),
                    None => tool_error(&format!("No note {id}")),
                }
            }),
        });
    server.resources = vec![json!({
        "uri": "note://1",
        "name": "note",
        "description": "The first note.",
        "mimeType": "application/json",
    })];
    server.read_resource = Some(Arc::new(|uri| {
        (uri == "note://1").then(|| json!({ "contents": [{ "uri": uri, "mimeType": "application/json", "text": notes()[0].to_string() }] }))
    }));
    server.prompts = vec![json!({
        "name": "summarize",
        "description": "Ask for a summary of one note.",
        "arguments": [{ "name": "id", "required": true }],
    })];
    server.get_prompt = Some(Arc::new(|name, args| {
        (name == "summarize").then(|| {
            let id = args.get("id").and_then(Value::as_str).unwrap_or_default();
            json!({ "messages": [{ "role": "user", "content": { "type": "text", "text": format!("Summarize note {id}") } }] })
        })
    }));
    server
}

/// The tests' small stdio server: `ping`, one resource, one prompt.
pub fn tiny_server() -> SimpleServer {
    let mut server = SimpleServer::new("tiny", "0").tool(SimpleTool {
        name: "ping".into(),
        description: "Reply pong.".into(),
        properties: json!({}),
        required: vec![],
        output_schema: None,
        annotations: Some(json!({ "readOnlyHint": true })),
        handler: handler(|_| text_result(json!({ "ok": true }).to_string())),
    });
    server.resources = vec![json!({
        "uri": "https://example.com/memo/hello",
        "name": "hello",
        "description": "A short memo.",
        "mimeType": "text/plain",
    })];
    server.read_resource = Some(Arc::new(|uri| {
        (uri == "https://example.com/memo/hello")
            .then(|| json!({ "contents": [{ "uri": uri, "mimeType": "text/plain", "text": "hello" }] }))
    }));
    server.prompts = vec![json!({ "name": "greet", "description": "Greet someone.", "arguments": [{ "name": "name", "required": true }] })];
    server.get_prompt = Some(Arc::new(|name, args| {
        (name == "greet").then(|| {
            let who = args.get("name").and_then(Value::as_str).unwrap_or_default();
            json!({ "messages": [{ "role": "user", "content": { "type": "text", "text": format!("Hello {who}") } }] })
        })
    }));
    server
}

/// Serve one built-in server on this process's stdio until stdin closes.
pub async fn serve_stdio(handler: Arc<dyn Handler>) {
    serve(crate::mcp::stdio::own_stdio(), handler).await;
}

/// `test-fixture <name>`: servers the integration tests start as child processes.
pub async fn run_fixture(name: &str) -> Result<(), String> {
    match name {
        "tiny" => serve_stdio(Arc::new(tiny_server())).await,
        // Stands in for a nested mcptocodemode: it answers the handshake under that name.
        "self" => serve_stdio(Arc::new(crate::server::BareServer)).await,
        // Never answers.
        "silent" => {
            let mut stdin = tokio::io::stdin();
            let mut sink = tokio::io::sink();
            let _ = tokio::io::copy(&mut stdin, &mut sink).await;
            std::future::pending::<()>().await;
        }
        // Serves tiny once the file named by FIXTURE_GATE exists.
        "gated" => {
            let gate = std::env::var("FIXTURE_GATE").map_err(|e| e.to_string())?;
            while !std::path::Path::new(&gate).exists() {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            serve_stdio(Arc::new(tiny_server())).await
        }
        "exit" => std::process::exit(2),
        other => return Err(format!("Unknown fixture {other}")),
    }
    Ok(())
}
