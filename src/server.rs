//! The MCP server this crate is: three tools over a CodeMode session.

use crate::BoxFuture;
use crate::codemode::CodeMode;
use crate::install::InstallRequest;
use crate::mcp::RpcError;
use crate::mcp::server::{Handler, Session};
use crate::upstream::SELF_NAME;
use serde_json::{Map, Value, json};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

/// How long a person has to answer an install confirmation.
const CONFIRM_TIMEOUT_MS: u64 = 5 * 60_000;

#[derive(Default, Clone)]
pub struct CodeModeServerOptions {
    /// The host refuses methods not marked read-only. execute is then announced as read-only too.
    pub read_only: bool,
    /// The registry is on: search lists installable servers and codemode.install exists.
    pub registry: bool,
}

/// Settles when the catalog is complete. Each tool call waits for it.
pub type Ready = Arc<dyn Fn() -> BoxFuture<'static, ()> + Send + Sync>;

pub struct CodeModeServer {
    mode: Arc<CodeMode>,
    ready: Option<Ready>,
    tools: Value,
    /// The connected client, once it has sent a request. Install confirmations go through it.
    session: Arc<OnceLock<Arc<Session>>>,
}

/// Ask the person at the client to approve an install, through MCP elicitation.
/// Fails with the terminal command when the client cannot ask.
pub async fn confirm_install(session: &Session, request: &InstallRequest) -> Result<bool, String> {
    if !session.can_elicit() {
        return Err(format!(
            "Installing {} needs your confirmation, and this client cannot ask for it. Run this in a terminal, then restart the agent: mcptocodemode add {}",
            request.server.name, request.server.name
        ));
    }
    let params = json!({
        "message": request.message,
        "requestedSchema": {
            "type": "object",
            "properties": { "install": { "type": "boolean", "title": "Install", "description": "Run this server now and save it." } },
            "required": ["install"],
        },
    });
    let answer =
        session.peer.request("elicitation/create", Some(params), Duration::from_millis(CONFIRM_TIMEOUT_MS)).await.map_err(|e| e.message)?;
    Ok(answer.get("action").and_then(Value::as_str) == Some("accept")
        && answer.pointer("/content/install").and_then(Value::as_bool) == Some(true))
}

/// search and describe only read the catalog. Clients use this to approve them without asking.
fn read_only_hints() -> Value {
    json!({ "readOnlyHint": true, "idempotentHint": true, "openWorldHint": false })
}

pub fn tool_definitions(options: &CodeModeServerOptions) -> Value {
    let mut execute_description = vec![
        "Run one JavaScript program that finds the methods it needs, calls them, filters, and returns only the answer. No network, filesystem, or credentials.",
        "Each upstream server is a global: `await notes.get({ id: \"1\" })`. Look methods up inside the program with `await codemode.search(\"query\")` and `await codemode.describe(\"server.method\")`.",
        "The code is an async function body. A method resolves to the value in its signature; when that is Promise<unknown>, sample it before returning anything large. Independent calls run concurrently with Promise.all.",
        "let and const do not survive between runs. Put what the next run needs on `state`:",
        "run 1 `state.threads = await gmail.search_threads({ query: \"newer_than:7d\" }); return state.threads.length;`",
        "run 2 `return state.threads.filter((thread) => thread.unread).length;`",
        "Images and binary results arrive as { $handle, type, mimeType }. Pass that object to another tool and it receives the bytes.",
        "reset: true starts an empty session. console.log output is returned.",
    ];
    if options.read_only {
        execute_description.push("This session is read-only: methods their server does not mark read-only are refused.");
    }
    if options.registry {
        execute_description.push("search also lists `available` servers from the MCP registry; `await codemode.install(name)` asks the user, connects it, and binds it for the rest of the program.");
    }
    let execute_hints = if options.read_only {
        // With a read-only policy, execute can only reach methods their servers mark read-only.
        json!({ "readOnlyHint": true, "destructiveHint": false, "idempotentHint": false, "openWorldHint": true })
    } else {
        // execute can call any upstream tool, including ones that write.
        json!({ "readOnlyHint": false, "destructiveHint": true, "idempotentHint": false, "openWorldHint": true })
    };
    json!([
        {
            "name": "search",
            "title": "Search tools",
            "description": "Find methods on the upstream MCP servers by keyword. Lists every configured server and a few matches; the top ones include their TypeScript signature. Every server also has resources.list, resources.read, resources.templates, prompts.list, and prompts.get. execute can do the same lookup itself with codemode.search.",
            "inputSchema": {
                "$schema": "http://json-schema.org/draft-07/schema#",
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Words that describe the tool you need. Empty lists a sample of tools." },
                    "server": { "description": "Limit the search to one server ident, for example \"notes\".", "type": "string" },
                    "limit": { "description": "How many matches to return. Default 8.", "type": "integer", "minimum": 1, "maximum": 25 }
                },
                "required": ["query"]
            },
            "annotations": read_only_hints(),
            "execution": { "taskSupport": "forbidden" }
        },
        {
            "name": "describe",
            "title": "Describe a tool",
            "description": "Return the TypeScript signature for one server or one method: \"notes\", \"notes.get\", or \"notes.resources.read\". The first dot separates the server from the method. Inside execute, codemode.describe does the same.",
            "inputSchema": {
                "$schema": "http://json-schema.org/draft-07/schema#",
                "type": "object",
                "properties": {
                    "target": { "type": "string", "description": "A server ident (\"notes\"), a tool (\"notes.get\"), or a protocol method (\"notes.resources.read\", \"notes.prompts.get\")." }
                },
                "required": ["target"]
            },
            "annotations": read_only_hints(),
            "execution": { "taskSupport": "forbidden" }
        },
        {
            "name": "execute",
            "title": "Execute code",
            "description": execute_description.join(" "),
            "inputSchema": {
                "$schema": "http://json-schema.org/draft-07/schema#",
                "type": "object",
                "properties": {
                    "code": { "type": "string", "description": "JavaScript run in a sandbox. Write an async function body, or a function such as `async () => { ... }`. Each server is a global. Return only the value you need." },
                    "timeout_ms": { "description": "Wall-clock limit for this run.", "type": "integer", "exclusiveMinimum": 0, "maximum": 9007199254740991u64 },
                    "reset": { "description": "Start from an empty session: no state, no globals, no handles.", "type": "boolean" }
                },
                "required": ["code"]
            },
            "annotations": execute_hints,
            "execution": { "taskSupport": "forbidden" }
        }
    ])
}

impl CodeModeServer {
    pub fn new(mode: Arc<CodeMode>, ready: Option<Ready>, options: CodeModeServerOptions) -> Self {
        CodeModeServer { mode, ready, tools: tool_definitions(&options), session: Arc::default() }
    }

    /// Record the client session in `slot` when the first request arrives.
    pub fn with_session_slot(mut self, slot: Arc<OnceLock<Arc<Session>>>) -> Self {
        self.session = slot;
        self
    }

    async fn call_tool(&self, params: Value) -> Result<Value, RpcError> {
        let Some(name) = params.get("name").and_then(Value::as_str) else {
            return Err(RpcError::invalid_params("Invalid params: expected a tool name"));
        };
        let empty = Value::Object(Map::new());
        let args = match params.get("arguments") {
            None | Some(Value::Null) => &empty,
            Some(args) => args,
        };
        let checked = match name {
            "search" => validate(
                args,
                &[("query", Field::Str, true), ("server", Field::Str, false), ("limit", Field::Int(Some(1), Some(25), false), false)],
            ),
            "describe" => validate(args, &[("target", Field::Str, true)]),
            "execute" => validate(
                args,
                &[("code", Field::Str, true), ("timeout_ms", Field::Int(None, None, true), false), ("reset", Field::Bool, false)],
            ),
            other => return Ok(error_result(&format!("MCP error -32602: Tool {other} not found"))),
        };
        if let Err(message) = checked {
            return Ok(error_result(&format!("MCP error -32602: Input validation error: Invalid arguments for tool {name}: {message}")));
        }
        if let Some(ready) = &self.ready {
            ready().await;
        }
        let text = |key: &str| args.get(key).and_then(Value::as_str).unwrap_or_default().to_string();
        match name {
            "search" => {
                let query = text("query");
                let server = args.get("server").and_then(Value::as_str);
                let limit = args.get("limit").and_then(Value::as_f64).map(|n| n as i64);
                match self.mode.search(&query, server, limit) {
                    Ok(mut local) => {
                        if let Some(extra) = self.mode.discover(&query).await {
                            local.extend(extra);
                        }
                        Ok(json_result(Value::Object(local)))
                    }
                    Err(error) => Ok(error_result(&error)),
                }
            }
            "describe" => {
                let target = text("target");
                match self.mode.describe(&target) {
                    Ok(typescript) => Ok(json!({
                        "content": [{ "type": "text", "text": typescript }],
                        "structuredContent": { "target": target, "typescript": typescript },
                    })),
                    Err(error) => Ok(error_result(&error)),
                }
            }
            _ => {
                let code = text("code");
                let timeout = args.get("timeout_ms").and_then(Value::as_f64).map(|n| n as u64);
                let reset = args.get("reset").and_then(Value::as_bool).unwrap_or(false);
                let result = self.mode.execute(&code, timeout, reset).await;
                Ok(json_result(result.to_json()))
            }
        }
    }
}

impl Handler for CodeModeServer {
    fn server_info(&self) -> Value {
        json!({ "name": SELF_NAME, "version": crate::VERSION })
    }

    fn capabilities(&self) -> Value {
        json!({ "tools": { "listChanged": true } })
    }

    fn handle(&self, session: Arc<Session>, method: String, params: Value) -> BoxFuture<'static, Result<Value, RpcError>> {
        let _ = self.session.set(session);
        match method.as_str() {
            "tools/list" => {
                let tools = self.tools.clone();
                Box::pin(async move { Ok(json!({ "tools": tools })) })
            }
            "tools/call" => {
                let me = CodeModeServer {
                    mode: self.mode.clone(),
                    ready: self.ready.clone(),
                    tools: Value::Null,
                    session: self.session.clone(),
                };
                Box::pin(async move { me.call_tool(params).await })
            }
            _ => Box::pin(async { Err(RpcError::method_not_found()) }),
        }
    }
}

/// A server that answers the handshake and nothing else. A nested copy of
/// this server serves it, so the parent recognizes its own entry.
pub struct BareServer;

impl Handler for BareServer {
    fn server_info(&self) -> Value {
        json!({ "name": SELF_NAME, "version": crate::VERSION })
    }

    fn capabilities(&self) -> Value {
        json!({})
    }

    fn handle(&self, _session: Arc<Session>, _method: String, _params: Value) -> BoxFuture<'static, Result<Value, RpcError>> {
        Box::pin(async { Err(RpcError::method_not_found()) })
    }
}

enum Field {
    Str,
    Bool,
    /// Minimum, maximum, and whether it must be above zero.
    Int(Option<i64>, Option<i64>, bool),
}

fn received(value: Option<&Value>) -> &'static str {
    match value {
        None => "undefined",
        Some(Value::Null) => "null",
        Some(Value::Bool(_)) => "boolean",
        Some(Value::Number(_)) => "number",
        Some(Value::String(_)) => "string",
        Some(Value::Array(_)) => "array",
        Some(Value::Object(_)) => "object",
    }
}

/// The checks and wording of the zod schemas the TypeScript server declared.
fn validate(args: &Value, fields: &[(&str, Field, bool)]) -> Result<(), String> {
    let Value::Object(map) = args else {
        return Err(format!("Invalid input: expected object, received {}", received(Some(args))));
    };
    let mut issues = Vec::new();
    for (key, field, required) in fields {
        let value = map.get(*key);
        if value.is_none() && !required {
            continue;
        }
        let issue =
            match field {
                Field::Str => (!matches!(value, Some(Value::String(_))))
                    .then(|| format!("Invalid input: expected string, received {}", received(value))),
                Field::Bool => (!matches!(value, Some(Value::Bool(_))))
                    .then(|| format!("Invalid input: expected boolean, received {}", received(value))),
                Field::Int(min, max, positive) => match value.and_then(Value::as_f64) {
                    None => Some(format!("Invalid input: expected number, received {}", received(value))),
                    Some(n) if n.fract() != 0.0 => Some("Invalid input: expected int, received number".to_string()),
                    Some(n) if n.abs() > 9007199254740991.0 => Some(if n > 0.0 {
                        "Too big: expected int to be <=9007199254740991".to_string()
                    } else {
                        "Too small: expected int to be >=-9007199254740991".to_string()
                    }),
                    Some(n) => {
                        let mut found = None;
                        if *positive && n <= 0.0 {
                            found = Some("Too small: expected number to be >0".to_string());
                        } else if let Some(min) = min
                            && n < *min as f64
                        {
                            found = Some(format!("Too small: expected number to be >={min}"));
                        } else if let Some(max) = max
                            && n > *max as f64
                        {
                            found = Some(format!("Too big: expected number to be <={max}"));
                        }
                        found
                    }
                },
            };
        if let Some(issue) = issue {
            issues.push(format!("{issue} at {key}"));
        }
    }
    if issues.is_empty() { Ok(()) } else { Err(issues.join("\n")) }
}

fn json_result(value: Value) -> Value {
    let text = crate::jsstr::pretty(&value);
    let structured = if value.is_object() { value } else { json!({ "value": value }) };
    json!({ "content": [{ "type": "text", "text": text }], "structuredContent": structured })
}

fn error_result(message: &str) -> Value {
    json!({ "content": [{ "type": "text", "text": message }], "isError": true })
}
