use crate::catalog::find_server;
use crate::collate::locale_compare;
use crate::describe::compact_signature;
use crate::jsstr;
use crate::types::{Catalog, ServerNamespace, ToolKind, ToolRecord};
use serde_json::{Map, Value};

const STOP: &[&str] = &["a", "an", "the", "to", "of", "for", "and", "or", "in", "on", "with", "from", "by", "is", "it", "at"];

/// Hits that carry a signature, and the longest signature worth inlining.
const SIGNED_HITS: usize = 3;
const MAX_SIGNATURE_CHARS: usize = 1_200;

fn tokens(text: &str) -> Vec<String> {
    text.to_lowercase()
        .split(|c: char| !(c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_'))
        .filter(|token| jsstr::len(token) > 1 && !STOP.contains(token))
        .map(str::to_string)
        .collect()
}

fn one_line(description: &str) -> String {
    let line = jsstr::squash_spaces(description);
    if jsstr::len(&line) <= 220 {
        return line;
    }
    format!("{}…", jsstr::head(&line, 219))
}

fn score_tool(query: &str, query_tokens: &[String], server: &ServerNamespace, tool: &ToolRecord) -> u64 {
    if query_tokens.is_empty() {
        return 1;
    }
    let method = tool.method.to_lowercase();
    let name = tool.name.to_lowercase();
    let description = tool.description.to_lowercase();
    let server_name = format!("{} {}", server.name, server.ident).to_lowercase();
    let mut score = 0;
    for token in query_tokens {
        if method == *token || name == *token {
            score += 12;
        } else if method.contains(token.as_str()) || name.contains(token.as_str()) {
            score += 6;
        }
        if description.contains(token.as_str()) {
            score += 2;
        }
        if server_name.contains(token.as_str()) {
            score += 3;
        }
    }
    if description.contains(query.to_lowercase().trim()) {
        score += 4;
    }
    score
}

pub struct SearchOptions<'a> {
    pub server: Option<&'a str>,
    pub limit: Option<i64>,
}

/// `{ servers, hits }` for a query, as the `search` tool returns it.
pub fn search_catalog(catalog: &Catalog, query: &str, options: SearchOptions<'_>) -> Result<Map<String, Value>, String> {
    let limit = options.limit.unwrap_or(8).clamp(1, 25) as usize;
    let servers: Vec<Value> = catalog
        .servers
        .iter()
        .map(|server| {
            let mut entry = Map::new();
            entry.insert("name".into(), server.name.clone().into());
            entry.insert("ident".into(), server.ident.clone().into());
            entry.insert("toolCount".into(), (server.tools.iter().filter(|tool| tool.kind != ToolKind::Protocol).count() as u64).into());
            if server.connecting() {
                // Its tools are unknown, which is not the same as having none.
                entry.insert("connecting".into(), true.into());
            }
            if let Some(error) = &server.error {
                entry.insert("error".into(), error.clone().into());
            }
            Value::Object(entry)
        })
        .collect();

    let pool: Vec<&ServerNamespace> = match options.server {
        Some(name) if !name.is_empty() => match find_server(catalog, name) {
            Some(found) => vec![found],
            None => {
                let known: Vec<&str> = catalog.servers.iter().map(|s| s.ident.as_str()).collect();
                return Err(format!("Unknown server \"{name}\". Known servers: {}", known.join(", ")));
            }
        },
        _ => catalog.servers.iter().collect(),
    };

    let query_tokens = tokens(query);
    let mut hits: Vec<(u64, &ServerNamespace, &ToolRecord)> = Vec::new();
    for server in pool {
        for tool in &server.tools {
            if query_tokens.is_empty() && tool.kind == ToolKind::Protocol {
                continue;
            }
            let score = score_tool(query, &query_tokens, server, tool);
            if !query_tokens.is_empty() && score == 0 {
                continue;
            }
            hits.push((score, server, tool));
        }
    }
    hits.sort_by(|a, b| {
        b.0.cmp(&a.0).then_with(|| locale_compare(&a.1.ident, &b.1.ident)).then_with(|| locale_compare(&a.2.method, &b.2.method))
    });
    // An empty query is a sample, not a lookup, so it stays short.
    let signed = if query_tokens.is_empty() { 0 } else { SIGNED_HITS };
    let hits: Vec<Value> = hits
        .into_iter()
        .take(limit)
        .enumerate()
        .map(|(index, (score, server, tool))| {
            let mut hit = Map::new();
            hit.insert("server".into(), server.ident.clone().into());
            hit.insert("method".into(), tool.method.clone().into());
            hit.insert("tool".into(), tool.name.clone().into());
            hit.insert("description".into(), one_line(&tool.description).into());
            hit.insert(
                "required".into(),
                tool.input_schema.get("required").filter(|r| r.is_array()).cloned().unwrap_or(Value::Array(vec![])),
            );
            hit.insert("score".into(), score.into());
            if index < signed {
                let signature = compact_signature(server, tool);
                if jsstr::len(&signature) <= MAX_SIGNATURE_CHARS {
                    hit.insert("signature".into(), signature.into());
                }
            }
            Value::Object(hit)
        })
        .collect();
    let mut out = Map::new();
    out.insert("servers".into(), Value::Array(servers));
    out.insert("hits".into(), Value::Array(hits));
    Ok(out)
}
