//! `String.prototype.localeCompare` as Node runs it with ICU's root collation,
//! for the ASCII names this crate sorts: punctuation before digits before
//! letters, letters compared without case first, lowercase before uppercase.

use std::cmp::Ordering;

const PUNCTUATION: &str = "_-,;:!?.'\"()[]{}@*/\\&#%`^+<=>|~$";

fn primary(ch: char) -> (u32, u32) {
    if ch.is_whitespace() {
        return (0, ch as u32);
    }
    if let Some(index) = PUNCTUATION.find(ch) {
        return (1, index as u32);
    }
    if ch.is_ascii_digit() {
        return (2, ch as u32);
    }
    if ch.is_ascii_alphabetic() {
        return (3, ch.to_ascii_lowercase() as u32);
    }
    (4, ch as u32)
}

pub fn locale_compare(a: &str, b: &str) -> Ordering {
    let left: Vec<(u32, u32)> = a.chars().map(primary).collect();
    let right: Vec<(u32, u32)> = b.chars().map(primary).collect();
    match left.cmp(&right) {
        Ordering::Equal => {}
        other => return other,
    }
    // Same letters: lowercase sorts before uppercase at the first difference.
    for (x, y) in a.chars().zip(b.chars()) {
        if x != y {
            let x_lower = x.is_lowercase();
            let y_lower = y.is_lowercase();
            if x_lower != y_lower {
                return if x_lower { Ordering::Less } else { Ordering::Greater };
            }
            return x.cmp(&y);
        }
    }
    a.len().cmp(&b.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn orders_like_icu() {
        let mut names = vec!["getLabel", "get_label", "GetLabel", "get-label", "get1", "geta"];
        names.sort_by(|a, b| locale_compare(a, b));
        assert_eq!(names, vec!["get_label", "get-label", "get1", "geta", "getLabel", "GetLabel"]);
        assert_eq!(locale_compare("API_KEY", "APIKEY"), Ordering::Less);
        assert_eq!(locale_compare("a", "B"), Ordering::Less);
        assert_eq!(locale_compare("a", "A"), Ordering::Less);
    }
}
