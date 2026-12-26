use crate::catalog::{find_server, find_tool};
use crate::jsstr;
use crate::schema::{RenderOpts, input_type, schema_to_type};
use crate::types::{Catalog, ServerNamespace, ToolKind, ToolRecord};

fn comment(description: &str, max: usize) -> String {
    let text = description.replace("*/", "* /");
    let text = text.trim();
    if text.is_empty() {
        return String::new();
    }
    let clipped = if jsstr::len(text) > max { format!("{}…", jsstr::head(text, max - 1)) } else { text.to_string() };
    let lines: Vec<&str> = clipped.split('\n').collect();
    if lines.len() == 1 {
        return format!("/** {} */\n", lines[0]);
    }
    let body: Vec<String> = lines.iter().map(|line| format!(" * {line}")).collect();
    format!("/**\n{}\n */\n", body.join("\n"))
}

fn signature(name: &str, tool: &ToolRecord, doc_chars: usize) -> String {
    let (ty, optional) = input_type(&tool.input_schema, RenderOpts { doc_chars });
    let header = comment(&tool.description, if doc_chars == 160 { 160 } else { 2000 });
    format!("{header}{name}(input{}: {ty}): Promise<{}>;", if optional { "?" } else { "" }, output_type(tool, doc_chars))
}

/// One-line-per-property call signature without the doc header, for search hits.
pub fn compact_signature(server: &ServerNamespace, tool: &ToolRecord) -> String {
    let (ty, optional) = input_type(&tool.input_schema, RenderOpts { doc_chars: 80 });
    format!("{}.{}(input{}: {ty}): Promise<{}>", server.ident, tool.method, if optional { "?" } else { "" }, output_type(tool, 80))
}

/// The resolved value's type. `unknown` when the server declares no output schema.
fn output_type(tool: &ToolRecord, doc_chars: usize) -> String {
    match &tool.output_schema {
        Some(schema) => schema_to_type(Some(schema), 1, RenderOpts { doc_chars }),
        None => "unknown".into(),
    }
}

fn indent(block: &str) -> String {
    block.split('\n').map(|line| format!("  {line}")).collect::<Vec<_>>().join("\n")
}

const PROTOCOL_GROUPS: [&str; 2] = ["resources", "prompts"];
const SERVER_CHAR_BUDGET: usize = 24_000;

/// The server part of a describe target.
pub fn target_server(target: &str) -> &str {
    let trimmed = target.trim();
    trimmed.split_once('.').map_or(trimmed, |(server, _)| server)
}

pub fn describe_target(catalog: &Catalog, target: &str) -> Result<String, String> {
    let trimmed = target.trim();
    if trimmed.is_empty() {
        return Err("describe needs a target like \"notes\" or \"notes.get\"".into());
    }
    let server_name = target_server(trimmed);
    let method_name = trimmed.split_once('.').map(|(_, method)| method);
    let Some(server) = find_server(catalog, server_name) else {
        let known: Vec<&str> = catalog.servers.iter().map(|s| s.ident.as_str()).collect();
        let known = if known.is_empty() { "(none)".to_string() } else { known.join(", ") };
        return Err(format!("Unknown server \"{server_name}\". Known servers: {known}"));
    };
    if let (Some(error), Some(_)) = (&server.error, method_name) {
        return Err(format!("{} did not connect: {error}", server.ident));
    }
    let Some(method_name) = method_name else { return Ok(render_server(server)) };
    let Some(tool) = find_tool(server, method_name) else {
        let known: Vec<&str> = server.tools.iter().map(|t| t.method.as_str()).collect();
        return Err(format!("Unknown method \"{method_name}\" on {}. Methods: {}", server.ident, known.join(", ")));
    };
    Ok(signature(&format!("{}.{}", server.ident, tool.method), tool, 800))
}

fn render_server(server: &ServerNamespace) -> String {
    if let Some(error) = &server.error {
        return format!("declare const {}: {{}};\n// {} did not connect: {error}", server.ident, server.ident);
    }
    let mut blocks: Vec<String> = Vec::new();
    for group in PROTOCOL_GROUPS {
        let prefix = format!("{group}.");
        let members: Vec<String> = server
            .tools
            .iter()
            .filter(|tool| tool.kind == ToolKind::Protocol && tool.method.starts_with(&prefix))
            .map(|tool| indent(&signature(&tool.method[prefix.len()..], tool, 160)))
            .collect();
        if !members.is_empty() {
            blocks.push(format!("{group}: {{\n{}\n}};", members.join("\n")));
        }
    }
    let mut used: usize = blocks.iter().map(|b| jsstr::len(b)).sum();
    let mut hidden = 0;
    for tool in &server.tools {
        if tool.kind == ToolKind::Protocol {
            continue;
        }
        let block = signature(&tool.method, tool, 160);
        let size = jsstr::len(&block);
        if used + size > SERVER_CHAR_BUDGET && blocks.len() > PROTOCOL_GROUPS.len() {
            hidden += 1;
            continue;
        }
        blocks.push(block);
        used += size;
    }
    let note = if hidden > 0 {
        format!("\n\n// {hidden} more methods omitted. Call describe(\"{}.method\") for one signature.", server.ident)
    } else {
        String::new()
    };
    let body: Vec<String> = blocks.iter().map(|b| indent(b)).collect();
    format!("declare const {}: {{\n{}\n}};{note}", server.ident, body.join("\n"))
}

pub fn render_sdk(catalog: &Catalog) -> String {
    let header = "// Generated by mcptocodemode. Do not edit.\n// Inside execute(), call these methods. They return Promises.\n";
    if catalog.servers.is_empty() {
        return format!("{header}\n// No upstream servers are connected.\n");
    }
    let parts: Vec<String> = catalog.servers.iter().map(|server| describe_target(catalog, &server.ident).unwrap_or_default()).collect();
    format!("{header}\n{}\n", parts.join("\n\n"))
}
