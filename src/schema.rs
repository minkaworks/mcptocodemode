//! JSON Schema to TypeScript, for `describe` and search signatures.

use crate::jsstr;
use serde_json::Value;

#[derive(Clone, Copy)]
pub struct RenderOpts {
    pub doc_chars: usize,
}

impl Default for RenderOpts {
    fn default() -> Self {
        RenderOpts { doc_chars: 200 }
    }
}

fn clip(text: &str, max: usize) -> String {
    let clean = jsstr::squash_spaces(text);
    if jsstr::len(&clean) <= max {
        return clean;
    }
    format!("{}…", jsstr::head(&clean, max.saturating_sub(1)))
}

fn prop_key(name: &str) -> String {
    let mut chars = name.chars();
    let ok = match chars.next() {
        Some(c) if c.is_ascii_alphabetic() || c == '_' || c == '$' => chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$'),
        _ => false,
    };
    if ok { name.to_string() } else { jsstr::quote(name) }
}

fn literal(value: &Value) -> String {
    match value {
        Value::String(_) | Value::Number(_) | Value::Bool(_) | Value::Null => jsstr::stringify(value),
        _ => "unknown".into(),
    }
}

fn doc_line(description: Option<&Value>, indent: &str, opts: RenderOpts) -> String {
    let Some(text) = description.and_then(Value::as_str) else { return String::new() };
    if text.is_empty() {
        return String::new();
    }
    let text = clip(text, opts.doc_chars).replace("*/", "* /");
    format!("{indent}/** {text} */\n")
}

pub fn schema_to_type(schema: Option<&Value>, depth: usize, opts: RenderOpts) -> String {
    let Some(schema) = schema else { return "unknown".into() };
    let Some(obj) = schema.as_object() else {
        return "unknown".into();
    };
    if let Some(constant) = obj.get("const") {
        return literal(constant);
    }
    if let Some(Value::Array(values)) = obj.get("enum")
        && !values.is_empty()
    {
        return values.iter().map(literal).collect::<Vec<_>>().join(" | ");
    }
    let union = match obj.get("oneOf") {
        Some(Value::Array(parts)) => Some(parts),
        _ => match obj.get("anyOf") {
            Some(Value::Array(parts)) => Some(parts),
            _ => None,
        },
    };
    if let Some(parts) = union
        && !parts.is_empty()
    {
        let rendered: Vec<String> = parts.iter().map(|part| schema_to_type(Some(part), depth, opts)).collect();
        if rendered.iter().any(|part| part != "unknown") {
            return rendered.join(" | ");
        }
    }
    if let Some(Value::Array(types)) = obj.get("type") {
        return types
            .iter()
            .map(|t| {
                let mut copy = obj.clone();
                copy.insert("type".into(), t.clone());
                schema_to_type(Some(&Value::Object(copy)), depth, opts)
            })
            .collect::<Vec<_>>()
            .join(" | ");
    }
    let kind = obj.get("type").and_then(Value::as_str);
    if kind == Some("object") || obj.get("properties").is_some_and(|p| !p.is_null()) {
        return object_type(obj, depth, opts);
    }
    match kind {
        Some("array") => array_type(obj, depth, opts),
        Some("string") => "string".into(),
        Some("number") | Some("integer") => "number".into(),
        Some("boolean") => "boolean".into(),
        Some("null") => "null".into(),
        _ => "unknown".into(),
    }
}

fn object_type(schema: &serde_json::Map<String, Value>, depth: usize, opts: RenderOpts) -> String {
    let empty = serde_json::Map::new();
    let properties = schema.get("properties").and_then(Value::as_object).unwrap_or(&empty);
    let required: Vec<&str> =
        schema.get("required").and_then(Value::as_array).map(|items| items.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
    let pad = "  ".repeat(depth + 1);
    let end = "  ".repeat(depth);
    let mut lines = Vec::new();
    for (key, value) in properties {
        let optional = if required.contains(&key.as_str()) { "" } else { "?" };
        lines.push(format!(
            "{}{}{}{}: {};",
            doc_line(value.get("description"), &pad, opts),
            pad,
            prop_key(key),
            optional,
            schema_to_type(Some(value), depth + 1, opts)
        ));
    }
    match schema.get("additionalProperties") {
        Some(extra @ Value::Object(_)) => {
            lines.push(format!("{pad}[key: string]: {};", schema_to_type(Some(extra), depth + 1, opts)));
        }
        Some(Value::Bool(true)) => lines.push(format!("{pad}[key: string]: unknown;")),
        _ => {}
    }
    if lines.is_empty() {
        return if schema.get("additionalProperties") == Some(&Value::Bool(false)) {
            "{}".into()
        } else {
            "Record<string, unknown>".into()
        };
    }
    format!("{{\n{}\n{end}}}", lines.join("\n"))
}

fn array_type(schema: &serde_json::Map<String, Value>, depth: usize, opts: RenderOpts) -> String {
    if let Some(Value::Array(items)) = schema.get("items") {
        let parts: Vec<String> = items.iter().map(|item| schema_to_type(Some(item), depth, opts)).collect();
        return format!("[{}]", parts.join(", "));
    }
    let item = schema_to_type(schema.get("items"), depth, opts);
    // `A | B[]` is A or an array of B. An array of the union needs parentheses.
    if item.contains(" | ") { format!("({item})[]") } else { format!("{item}[]") }
}

/// Argument type for a tool. No required fields makes the argument optional.
pub fn input_type(schema: &Value, opts: RenderOpts) -> (String, bool) {
    let ty = schema_to_type(Some(schema), 1, opts);
    let required = schema.get("required").and_then(Value::as_array).map(|r| r.len()).unwrap_or(0);
    (ty, required == 0)
}
