use crate::ident::{unique_ident, unique_method_ident};
use crate::types::{Catalog, ListedTool, ServerNamespace, ToolKind, ToolRecord};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

fn empty_input() -> Value {
    json!({ "type": "object", "properties": {}, "additionalProperties": false })
}

fn resource_text() -> Value {
    json!({
        "type": "object",
        "required": ["uri"],
        "properties": {
            "uri": { "type": "string" },
            "mimeType": { "type": "string" },
            "text": { "description": "Resource text. JSON text is parsed." },
            "omitted": { "type": "boolean", "description": "True for a blob, which is not copied in." }
        }
    })
}

fn named_list(extra: Value) -> Value {
    let mut properties = json!({ "name": { "type": "string" }, "description": { "type": "string" } });
    if let (Some(props), Some(extra)) = (properties.as_object_mut(), extra.as_object()) {
        for (key, value) in extra {
            props.insert(key.clone(), value.clone());
        }
    }
    json!({ "type": "array", "items": { "type": "object", "required": ["name"], "properties": properties } })
}

/// Method, description, input schema, and output schema of each protocol method.
/// The output shapes match what `call_protocol` in upstream.rs returns.
pub fn protocol_methods() -> Vec<(&'static str, &'static str, Value, Value)> {
    vec![
        (
            "resources.list",
            "List resources this MCP server exposes.",
            empty_input(),
            named_list(json!({ "uri": { "type": "string" }, "mimeType": { "type": "string" }, "size": { "type": "number" } })),
        ),
        (
            "resources.read",
            "Read one resource by uri.",
            json!({
                "type": "object",
                "required": ["uri"],
                "additionalProperties": false,
                "properties": { "uri": { "type": "string", "description": "Resource URI." } }
            }),
            json!({ "anyOf": [resource_text(), { "type": "array", "items": resource_text() }] }),
        ),
        (
            "resources.templates",
            "List resource URI templates on this MCP server.",
            empty_input(),
            named_list(json!({ "uriTemplate": { "type": "string" }, "mimeType": { "type": "string" } })),
        ),
        (
            "prompts.list",
            "List prompts this MCP server exposes.",
            empty_input(),
            named_list(json!({ "arguments": named_list(json!({ "required": { "type": "boolean" } })) })),
        ),
        (
            "prompts.get",
            "Get one prompt by name. Pass arguments when the prompt requires them.",
            json!({
                "type": "object",
                "required": ["name"],
                "additionalProperties": false,
                "properties": {
                    "name": { "type": "string", "description": "Prompt name." },
                    "arguments": {
                        "type": "object",
                        "description": "Prompt arguments. Values are strings.",
                        "additionalProperties": { "type": "string" }
                    }
                }
            }),
            json!({
                "type": "object",
                "required": ["messages"],
                "properties": {
                    "description": { "type": "string" },
                    "messages": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "required": ["role", "content"],
                            "properties": {
                                "role": { "enum": ["user", "assistant"] },
                                "content": { "type": "object", "properties": { "type": { "type": "string" }, "text": { "type": "string" } } }
                            }
                        }
                    }
                }
            }),
        ),
    ]
}

pub const PROTOCOL: [&str; 5] = ["resources.list", "resources.read", "resources.templates", "prompts.list", "prompts.get"];

fn protocol_records(server: &str, ident: &str) -> Vec<ToolRecord> {
    protocol_methods()
        .into_iter()
        .map(|(method, description, input, output)| ToolRecord {
            server: server.into(),
            server_ident: ident.into(),
            name: method.into(),
            method: method.into(),
            description: description.into(),
            input_schema: input,
            output_schema: Some(output),
            // Listing and reading resources and prompts changes nothing upstream.
            annotations: Some(json!({ "readOnlyHint": true })),
            kind: ToolKind::Protocol,
        })
        .collect()
}

pub fn namespace_from_tools(server: &str, tools: &[ListedTool], used: &mut HashSet<String>) -> ServerNamespace {
    let ident = unique_ident(server, used);
    namespace_with_ident(server, &ident, tools)
}

/// Build a namespace under an ident the caller already reserved.
pub fn namespace_with_ident(server: &str, ident: &str, tools: &[ListedTool]) -> ServerNamespace {
    // `resources` and `prompts` are nested protocol objects on every server.
    let mut used: HashSet<String> = ["resources".to_string(), "prompts".to_string()].into_iter().collect();
    let mut records = protocol_records(server, ident);
    for tool in tools {
        records.push(ToolRecord {
            server: server.into(),
            server_ident: ident.into(),
            name: tool.name.clone(),
            method: unique_method_ident(&tool.name, &mut used),
            description: tool.description.clone().unwrap_or_default().trim().to_string(),
            input_schema: match &tool.input_schema {
                Some(schema @ Value::Object(_)) => schema.clone(),
                _ => empty_input(),
            },
            output_schema: tool.output_schema.clone().filter(Value::is_object),
            annotations: tool.annotations.clone().filter(Value::is_object),
            kind: ToolKind::Tool,
        });
    }
    ServerNamespace { name: server.into(), ident: ident.into(), tools: records, error: None }
}

pub fn failed_namespace(server: &str, message: &str, used: &mut HashSet<String>) -> ServerNamespace {
    ServerNamespace { name: server.into(), ident: unique_ident(server, used), tools: vec![], error: Some(message.into()) }
}

pub fn catalog_from_servers(groups: &[(&str, Vec<ListedTool>)]) -> Catalog {
    let mut used = HashSet::new();
    Catalog { servers: groups.iter().map(|(name, tools)| namespace_from_tools(name, tools, &mut used)).collect() }
}

/// Some gateways flatten tools as `server__tool`. Split on the first `__`.
pub fn catalog_from_flat_tools(tools: &[ListedTool]) -> Result<Catalog, String> {
    let mut order: Vec<String> = Vec::new();
    let mut groups: HashMap<String, Vec<ListedTool>> = HashMap::new();
    for tool in tools {
        let split = tool.name.find("__").filter(|at| *at > 0);
        let Some(at) = split else {
            return Err(format!("Expected a server__tool name, received \"{}\"", tool.name));
        };
        let server = tool.name[..at].to_string();
        let mut renamed = tool.clone();
        renamed.name = tool.name[at + 2..].to_string();
        if !groups.contains_key(&server) {
            order.push(server.clone());
        }
        groups.entry(server).or_default().push(renamed);
    }
    let owned: Vec<(String, Vec<ListedTool>)> = order
        .into_iter()
        .map(|name| {
            let list = groups.remove(&name).unwrap_or_default();
            (name, list)
        })
        .collect();
    let borrowed: Vec<(&str, Vec<ListedTool>)> = owned.iter().map(|(n, t)| (n.as_str(), t.clone())).collect();
    Ok(catalog_from_servers(&borrowed))
}

pub fn find_server<'a>(catalog: &'a Catalog, name_or_ident: &str) -> Option<&'a ServerNamespace> {
    catalog.servers.iter().find(|server| server.name == name_or_ident || server.ident == name_or_ident)
}

pub fn find_tool<'a>(server: &'a ServerNamespace, method_or_name: &str) -> Option<&'a ToolRecord> {
    server.tools.iter().find(|tool| tool.method == method_or_name || tool.name == method_or_name)
}
