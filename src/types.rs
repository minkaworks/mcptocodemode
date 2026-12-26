use serde_json::{Map, Value, json};
use std::sync::{Arc, RwLock};

/// A tool as an upstream server lists it. Schemas stay raw JSON.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ListedTool {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(rename = "inputSchema", default, skip_serializing_if = "Option::is_none")]
    pub input_schema: Option<Value>,
    #[serde(rename = "outputSchema", default, skip_serializing_if = "Option::is_none")]
    pub output_schema: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub annotations: Option<Value>,
}

impl ListedTool {
    pub fn named(name: &str) -> Self {
        ListedTool { name: name.into(), description: None, input_schema: None, output_schema: None, annotations: None }
    }

    /// Read a tool from a `tools/list` entry. Undefined when it has no name.
    pub fn from_value(value: &Value) -> Option<Self> {
        let name = value.get("name")?.as_str()?.to_string();
        Some(ListedTool {
            name,
            description: value.get("description").and_then(Value::as_str).map(str::to_string),
            input_schema: value.get("inputSchema").cloned(),
            output_schema: value.get("outputSchema").filter(|v| v.is_object()).cloned(),
            annotations: value.get("annotations").filter(|v| v.is_object()).cloned(),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolKind {
    Tool,
    /// Resources and prompts, present on every connected server.
    Protocol,
}

#[derive(Debug, Clone)]
pub struct ToolRecord {
    /// Config name of the upstream server.
    pub server: String,
    /// Global the sandbox exposes for that server.
    pub server_ident: String,
    /// Tool name as the upstream reports it. Protocol methods use the method path.
    pub name: String,
    /// Method name on the server global. Dotted for resources.* and prompts.*.
    pub method: String,
    pub description: String,
    pub input_schema: Value,
    pub output_schema: Option<Value>,
    pub annotations: Option<Value>,
    pub kind: ToolKind,
}

impl ToolRecord {
    pub fn read_only(&self) -> bool {
        self.annotations.as_ref().and_then(|a| a.get("readOnlyHint")).and_then(Value::as_bool) == Some(true)
    }
}

#[derive(Debug, Clone)]
pub struct ServerNamespace {
    pub name: String,
    pub ident: String,
    pub tools: Vec<ToolRecord>,
    /// Set when the server was configured but did not connect.
    pub error: Option<String>,
}

impl ServerNamespace {
    /// Not connected and not failed yet. Every other server has its protocol methods or an error.
    pub fn connecting(&self) -> bool {
        self.tools.is_empty() && self.error.is_none()
    }
}

#[derive(Debug, Clone, Default)]
pub struct Catalog {
    pub servers: Vec<ServerNamespace>,
}

/// The catalog the pool updates and the sandbox reads.
pub type SharedCatalog = Arc<RwLock<Catalog>>;

pub fn shared(catalog: Catalog) -> SharedCatalog {
    Arc::new(RwLock::new(catalog))
}

#[derive(Debug, Clone)]
pub struct ToolCall {
    pub server: String,
    pub method: String,
    pub tool: String,
    pub input: Map<String, Value>,
}

#[derive(Debug, Clone)]
pub struct CallTrace {
    pub server: String,
    pub method: String,
    pub ok: bool,
    pub ms: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Calls {
    /// One entry per method, when the run and every call succeeded.
    Summary(Vec<(String, String, u64, u64)>),
    /// One entry per call, in completion order.
    Trace(Vec<(String, String, bool, u64)>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct ExecuteResult {
    pub ok: bool,
    pub result: Option<Value>,
    pub error: Option<String>,
    pub logs: Vec<String>,
    pub calls: Calls,
}

impl ExecuteResult {
    pub fn failure(error: impl Into<String>) -> Self {
        ExecuteResult { ok: false, result: None, error: Some(error.into()), logs: vec![], calls: Calls::Trace(vec![]) }
    }

    /// The JSON the `execute` tool returns.
    pub fn to_json(&self) -> Value {
        let mut out = Map::new();
        out.insert("ok".into(), Value::Bool(self.ok));
        if self.ok {
            out.insert("result".into(), self.result.clone().unwrap_or(Value::Null));
        } else {
            out.insert("error".into(), Value::String(self.error.clone().unwrap_or_default()));
        }
        out.insert("logs".into(), json!(self.logs));
        let calls: Vec<Value> = match &self.calls {
            Calls::Summary(items) => items
                .iter()
                .map(|(server, method, count, ms)| json!({ "server": server, "method": method, "count": count, "ms": ms }))
                .collect(),
            Calls::Trace(items) => {
                items.iter().map(|(server, method, ok, ms)| json!({ "server": server, "method": method, "ok": ok, "ms": ms })).collect()
            }
        };
        out.insert("calls".into(), Value::Array(calls));
        Value::Object(out)
    }

    /// Total upstream calls the run made.
    pub fn call_count(&self) -> u64 {
        match &self.calls {
            Calls::Summary(items) => items.iter().map(|item| item.2).sum(),
            Calls::Trace(items) => items.len() as u64,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub timeout_ms: u64,
    pub memory_bytes: u64,
    pub max_calls: u64,
    pub max_code_chars: u64,
    pub max_result_chars: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Limits { timeout_ms: 30_000, memory_bytes: 64 * 1024 * 1024, max_calls: 100, max_code_chars: 100_000, max_result_chars: 200_000 }
    }
}

/// Limits a config file sets. Unset ones keep the defaults.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PartialLimits {
    pub timeout_ms: Option<u64>,
    pub memory_bytes: Option<u64>,
    pub max_calls: Option<u64>,
    pub max_code_chars: Option<u64>,
    pub max_result_chars: Option<u64>,
}

impl PartialLimits {
    pub fn merge(&mut self, other: &PartialLimits) {
        if other.timeout_ms.is_some() {
            self.timeout_ms = other.timeout_ms;
        }
        if other.memory_bytes.is_some() {
            self.memory_bytes = other.memory_bytes;
        }
        if other.max_calls.is_some() {
            self.max_calls = other.max_calls;
        }
        if other.max_code_chars.is_some() {
            self.max_code_chars = other.max_code_chars;
        }
        if other.max_result_chars.is_some() {
            self.max_result_chars = other.max_result_chars;
        }
    }

    pub fn resolve(&self) -> Limits {
        let d = Limits::default();
        Limits {
            timeout_ms: self.timeout_ms.unwrap_or(d.timeout_ms),
            memory_bytes: self.memory_bytes.unwrap_or(d.memory_bytes),
            max_calls: self.max_calls.unwrap_or(d.max_calls),
            max_code_chars: self.max_code_chars.unwrap_or(d.max_code_chars),
            max_result_chars: self.max_result_chars.unwrap_or(d.max_result_chars),
        }
    }
}

pub const PROTOCOL_VERSION: &str = "0.2";
