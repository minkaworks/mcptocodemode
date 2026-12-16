use std::collections::HashSet;

const RESERVED: &[&str] = &[
    "break",
    "case",
    "catch",
    "class",
    "const",
    "continue",
    "debugger",
    "default",
    "delete",
    "do",
    "else",
    "export",
    "extends",
    "false",
    "finally",
    "for",
    "function",
    "if",
    "import",
    "in",
    "instanceof",
    "new",
    "null",
    "return",
    "super",
    "switch",
    "this",
    "throw",
    "true",
    "try",
    "typeof",
    "var",
    "void",
    "while",
    "with",
    "let",
    "static",
    "yield",
    "enum",
    "await",
    "implements",
    "interface",
    "package",
    "private",
    "protected",
    "public",
    "arguments",
    "eval",
    "undefined",
    "NaN",
    "Infinity",
    "codemode",
    "state",
    "console",
    "globalThis",
    "constructor",
    "prototype",
];

/// Methods are properties (`notes.delete(...)`), so keywords are fine there.
const RESERVED_METHODS: &[&str] = &["constructor", "prototype"];

/// Turn an arbitrary MCP name into a JavaScript identifier.
pub fn to_ident(raw: &str) -> String {
    let ident = sanitize(raw);
    if RESERVED.contains(&ident.as_str()) { format!("{ident}_") } else { ident }
}

/// An identifier that does not collide with `used`.
pub fn unique_ident(raw: &str, used: &mut HashSet<String>) -> String {
    unique(to_ident(raw), used)
}

/// A method name that does not collide with `used`.
pub fn unique_method_ident(raw: &str, used: &mut HashSet<String>) -> String {
    let ident = sanitize(raw);
    let base = if RESERVED_METHODS.contains(&ident.as_str()) { format!("{ident}_") } else { ident };
    unique(base, used)
}

fn sanitize(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        let mapped = if ch.is_ascii_alphanumeric() || ch == '_' { ch } else { '_' };
        if mapped == '_' && out.ends_with('_') {
            continue;
        }
        out.push(mapped);
    }
    let trimmed = out.trim_matches('_');
    let mut ident = if trimmed.is_empty() { "tool".to_string() } else { trimmed.to_string() };
    if ident.starts_with(|c: char| c.is_ascii_digit()) {
        ident = format!("_{ident}");
    }
    ident
}

fn unique(base: String, used: &mut HashSet<String>) -> String {
    let mut ident = base.clone();
    let mut n = 2;
    while used.contains(&ident) {
        ident = format!("{base}_{n}");
        n += 1;
    }
    used.insert(ident.clone());
    ident
}
