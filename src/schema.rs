//! JSON Schema to TypeScript, for `describe` and search signatures.

use crate::jsstr;
use serde_json::Value;

/// An object with no known fields.
const ANY_OBJECT: &str = "Record<string, unknown>";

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

/// A JSON pointer segment, unescaped: `~1` is `/` and `~0` is `~`. Replacing
/// `~1` first keeps `~01` a `~1` rather than a `/`.
fn unescape(segment: &str) -> String {
    segment.replace("~1", "/").replace("~0", "~")
}

/// The value a local `#/$defs/...` or `#/definitions/...` pointer names.
fn ref_target<'a>(root: &'a Value, reference: &str) -> Option<&'a Value> {
    let pointer = reference.strip_prefix("#/")?;
    let mut parts = pointer.split('/');
    let container = parts.next()?;
    if container != "$defs" && container != "definitions" {
        return None;
    }
    let name = parts.next()?;
    let mut target = root.get(container)?.get(unescape(name).as_str())?;
    for part in parts {
        target = target.as_object()?.get(unescape(part).as_str())?;
    }
    Some(target)
}

/// The field names `schema` requires, with those of its `allOf` parts and of a
/// local `$ref`. `seen` holds the references already followed, each only once.
fn required_names<'a>(root: &'a Value, schema: &'a Value, seen: &mut Vec<&'a str>) -> Vec<&'a str> {
    let mut names: Vec<&str> =
        schema.get("required").and_then(Value::as_array).map(|items| items.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
    if let Some(reference) = schema.get("$ref").and_then(Value::as_str)
        && !seen.contains(&reference)
        && let Some(target) = ref_target(root, reference)
    {
        seen.push(reference);
        names.extend(required_names(root, target, seen));
    }
    if let Some(Value::Array(parts)) = schema.get("allOf") {
        for part in parts {
            names.extend(required_names(root, part, seen));
        }
    }
    names
}

/// The TypeScript type of `schema`. A local `$ref` renders as if the schema
/// it names was written in place.
pub fn schema_to_type(schema: Option<&Value>, depth: usize, opts: RenderOpts) -> String {
    let Some(schema) = schema else { return "unknown".into() };
    render(schema, Some(schema), depth, opts, &mut Vec::new())
}

/// `root` is the schema the render started at, where a local `$ref` looks.
/// `open` holds the references being rendered. A repeated one stops at
/// `unknown` instead of looping forever, and so does a fourth: types that all
/// refer to each other would otherwise render every possible path.
fn render(root: &Value, schema: Option<&Value>, depth: usize, opts: RenderOpts, open: &mut Vec<String>) -> String {
    render_part(root, schema, depth, opts, open, &[])
}

/// `render` for a schema that may be part of an `allOf`. `outer` holds the
/// field names the whole `allOf` requires, whichever part lists them.
fn render_part(root: &Value, schema: Option<&Value>, depth: usize, opts: RenderOpts, open: &mut Vec<String>, outer: &[&str]) -> String {
    let Some(schema) = schema else { return "unknown".into() };
    let Some(obj) = schema.as_object() else {
        return "unknown".into();
    };
    if let Some(reference) = obj.get("$ref").and_then(Value::as_str) {
        if open.len() < 3
            && !open.iter().any(|r| r == reference)
            && let Some(target) = ref_target(root, reference)
        {
            open.push(reference.into());
            let ty = render_part(root, Some(target), depth, opts, open, outer);
            open.pop();
            return ty;
        }
        return "unknown".into();
    }
    if let Some(constant) = obj.get("const") {
        return literal(constant);
    }
    if let Some(Value::Array(values)) = obj.get("enum")
        && !values.is_empty()
    {
        return values.iter().map(literal).collect::<Vec<_>>().join(" | ");
    }
    // Every part applies, and so do the keywords next to `allOf`. A part that
    // does not render says nothing about the type, so it is left out.
    if let Some(Value::Array(parts)) = obj.get("allOf") {
        let mut outer = outer.to_vec();
        outer.extend(required_names(root, schema, &mut Vec::new()));
        let mut own = obj.clone();
        own.remove("allOf");
        let own = Value::Object(own);
        let mut rendered: Vec<String> =
            std::iter::once(&own).chain(parts).map(|part| render_part(root, Some(part), depth, opts, open, &outer)).collect();
        rendered.retain(|part| part != "unknown");
        // A bare `type: object` adds nothing to another part, and its `Record`
        // would let any key through.
        if rendered.iter().any(|part| part != ANY_OBJECT) {
            rendered.retain(|part| part != ANY_OBJECT);
        } else {
            rendered.truncate(1);
        }
        return match rendered.len() {
            0 => "unknown".into(),
            1 => rendered.remove(0),
            // `A | B & C` is A, or B and C. A union part needs parentheses.
            _ => rendered
                .iter()
                .map(|part| if part.contains(" | ") { format!("({part})") } else { part.clone() })
                .collect::<Vec<_>>()
                .join(" & "),
        };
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
        let rendered: Vec<String> = parts.iter().map(|part| render_part(root, Some(part), depth, opts, open, outer)).collect();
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
                render_part(root, Some(&Value::Object(copy)), depth, opts, open, outer)
            })
            .collect::<Vec<_>>()
            .join(" | ");
    }
    let kind = obj.get("type").and_then(Value::as_str);
    if kind == Some("object") || obj.get("properties").is_some_and(|p| !p.is_null()) {
        return object_type(root, obj, depth, opts, open, outer);
    }
    match kind {
        Some("array") => array_type(root, obj, depth, opts, open),
        Some("string") => "string".into(),
        Some("number") | Some("integer") => "number".into(),
        Some("boolean") => "boolean".into(),
        Some("null") => "null".into(),
        _ => "unknown".into(),
    }
}

fn object_type(
    root: &Value,
    schema: &serde_json::Map<String, Value>,
    depth: usize,
    opts: RenderOpts,
    open: &mut Vec<String>,
    outer: &[&str],
) -> String {
    let empty = serde_json::Map::new();
    let properties = schema.get("properties").and_then(Value::as_object).unwrap_or(&empty);
    let required: Vec<&str> =
        schema.get("required").and_then(Value::as_array).map(|items| items.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
    let pad = "  ".repeat(depth + 1);
    let end = "  ".repeat(depth);
    let mut lines = Vec::new();
    for (key, value) in properties {
        let optional = if required.contains(&key.as_str()) || outer.contains(&key.as_str()) { "" } else { "?" };
        lines.push(format!(
            "{}{}{}{}: {};",
            doc_line(value.get("description"), &pad, opts),
            pad,
            prop_key(key),
            optional,
            render(root, Some(value), depth + 1, opts, open)
        ));
    }
    match schema.get("additionalProperties") {
        Some(extra @ Value::Object(_)) => {
            lines.push(format!("{pad}[key: string]: {};", render(root, Some(extra), depth + 1, opts, open)));
        }
        Some(Value::Bool(true)) => lines.push(format!("{pad}[key: string]: unknown;")),
        _ => {}
    }
    if lines.is_empty() {
        return if schema.get("additionalProperties") == Some(&Value::Bool(false)) { "{}".into() } else { ANY_OBJECT.into() };
    }
    format!("{{\n{}\n{end}}}", lines.join("\n"))
}

fn array_type(root: &Value, schema: &serde_json::Map<String, Value>, depth: usize, opts: RenderOpts, open: &mut Vec<String>) -> String {
    if let Some(Value::Array(items)) = schema.get("items") {
        let parts: Vec<String> = items.iter().map(|item| render(root, Some(item), depth, opts, open)).collect();
        return format!("[{}]", parts.join(", "));
    }
    let item = render(root, schema.get("items"), depth, opts, open);
    // `A | B[]` is A or an array of B. An array of the union needs parentheses,
    // and so does an array of an intersection.
    if item.contains(" | ") || item.contains(" & ") { format!("({item})[]") } else { format!("{item}[]") }
}

/// Argument type for a tool. No required fields makes the argument optional.
pub fn input_type(schema: &Value, opts: RenderOpts) -> (String, bool) {
    let ty = schema_to_type(Some(schema), 1, opts);
    (ty, required_names(schema, schema, &mut Vec::new()).is_empty())
}
