//! String helpers that count like JavaScript: lengths and slices in UTF-16 units.

/// `text.length` in JavaScript.
pub fn len(text: &str) -> usize {
    text.encode_utf16().count()
}

/// `text.slice(0, end)` in JavaScript, never splitting a character in two.
pub fn head(text: &str, end: usize) -> String {
    let mut units = 0;
    for (index, ch) in text.char_indices() {
        let width = ch.len_utf16();
        if units + width > end {
            return text[..index].to_string();
        }
        units += width;
    }
    text.to_string()
}

/// `text.replace(/\s+/g, " ").trim()`.
pub fn squash_spaces(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_space = false;
    for ch in text.chars() {
        if ch.is_whitespace() {
            in_space = true;
        } else {
            if in_space && !out.is_empty() {
                out.push(' ');
            }
            in_space = false;
            out.push(ch);
        }
    }
    out
}

/// `JSON.stringify(value)` for the values this crate produces.
pub fn stringify(value: &serde_json::Value) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "null".into())
}

/// `JSON.stringify(value, null, 2)`.
pub fn pretty(value: &serde_json::Value) -> String {
    serde_json::to_string_pretty(value).unwrap_or_else(|_| "null".into())
}

/// `JSON.stringify(text)`: a quoted string literal.
pub fn quote(text: &str) -> String {
    serde_json::to_string(text).unwrap_or_default()
}
