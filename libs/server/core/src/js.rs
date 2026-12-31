//! JavaScript string semantics.
//!
//! The index was first built by TypeScript code: chunk hashes, chunk sizes and detected subjects
//! depend on how JavaScript regexes, `trim()` and `length` behave. These helpers keep them exact.

use fancy_regex::RegexBuilder;
pub use fancy_regex::{Captures, Regex};

/// What `\s` matches in JavaScript: unlike Rust's, it includes U+FEFF and excludes U+0085.
const SPACE: &str = r"\t\n\x0B\x0C\r \u{A0}\u{1680}\u{2000}-\u{200A}\u{2028}\u{2029}\u{202F}\u{205F}\u{3000}\u{FEFF}";

/// Whole docs pages go through these regexes: the default limit (1M steps) is for short inputs.
const BACKTRACK_LIMIT: usize = 20_000_000;

/// Compiles a regex written for JavaScript. `flags` accepts `i` and `m`; `g` is the caller's choice
/// of method. Panics on an invalid pattern: patterns are constants or built from escaped text.
pub fn js_regex(pattern: &str, flags: &str) -> Regex {
    let translated = translate(pattern, flags.contains('m'));
    let inline = if flags.is_empty() { String::new() } else { format!("(?{flags})") };
    RegexBuilder::new(&format!("{inline}{translated}"))
        .backtrack_limit(BACKTRACK_LIMIT)
        .build()
        .unwrap_or_else(|err| panic!("invalid regex {pattern}: {err}"))
}

fn translate(pattern: &str, multiline: bool) -> String {
    // The usual spelling of "any character, newlines included".
    let pattern = pattern.replace(r"[\s\S]", r"(?s:.)");
    let mut out = String::with_capacity(pattern.len() * 2);
    let mut chars = pattern.chars().peekable();
    let mut in_class = false;
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                let Some(escaped) = chars.next() else { break };
                match (escaped, in_class) {
                    ('s', true) => out.push_str(SPACE),
                    ('s', false) => out.push_str(&format!("[{SPACE}]")),
                    ('S', false) => out.push_str(&format!("[^{SPACE}]")),
                    ('w', true) => out.push_str("0-9A-Za-z_"),
                    ('w', false) => out.push_str("[0-9A-Za-z_]"),
                    ('d', true) => out.push_str("0-9"),
                    ('d', false) => out.push_str("[0-9]"),
                    ('b', false) => {
                        out.push_str(r"(?:(?<=[0-9A-Za-z_])(?![0-9A-Za-z_])|(?<![0-9A-Za-z_])(?=[0-9A-Za-z_]))")
                    }
                    ('/', _) => out.push('/'),
                    _ => {
                        out.push('\\');
                        out.push(escaped);
                    }
                }
            }
            '[' if !in_class => {
                in_class = true;
                out.push('[');
                if chars.peek() == Some(&'^') {
                    chars.next();
                    out.push('^');
                }
            }
            ']' if in_class => {
                in_class = false;
                out.push(']');
            }
            // Set operators in Rust, plain characters in JavaScript.
            '[' | '&' | '~' if in_class => {
                out.push('\\');
                out.push(c);
            }
            '(' if chars.clone().take(3).collect::<String>() == "?s:" => {
                chars.nth(2);
                chars.next();
                chars.next();
                out.push_str("(?s:.)");
            }
            // JavaScript lines also end at a carriage return.
            '$' if multiline && !in_class => out.push_str(r"(?=[\n\r\u{2028}\u{2029}]|\z)"),
            '^' if multiline && !in_class => out.push_str(r"(?<![^\n\r\u{2028}\u{2029}])"),
            '.' if !in_class => out.push_str(r"[^\n\r\u{2028}\u{2029}]"),
            _ => out.push(c),
        }
    }
    out
}

/// A regex literal: compiled on first use, then shared.
#[macro_export]
macro_rules! re {
    ($pattern:expr) => {
        $crate::re!($pattern, "")
    };
    ($pattern:expr, $flags:expr) => {{
        static RE: std::sync::LazyLock<$crate::js::Regex> =
            std::sync::LazyLock::new(|| $crate::js::js_regex($pattern, $flags));
        &*RE
    }};
}

/// Escapes text for use inside a `js_regex` pattern.
pub fn escape_regex(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if r".*+?^${}()|[]\".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// Matching helpers without the `Result`: fancy-regex only fails past its backtracking limit, where
/// treating the text as not matching is the safe answer.
pub trait JsRegex {
    fn test(&self, text: &str) -> bool;
    fn exec<'t>(&self, text: &'t str) -> Option<Captures<'t, str>>;
    fn replace_all_with(&self, text: &str, replacement: impl FnMut(&Captures<'_, str>) -> String) -> String;
    fn remove_all(&self, text: &str) -> String {
        self.replace_all_with(text, |_| String::new())
    }
}

impl JsRegex for Regex {
    fn test(&self, text: &str) -> bool {
        self.is_match(text).unwrap_or(false)
    }

    fn exec<'t>(&self, text: &'t str) -> Option<Captures<'t, str>> {
        self.captures(text).ok().flatten()
    }

    fn replace_all_with(&self, text: &str, mut replacement: impl FnMut(&Captures<'_, str>) -> String) -> String {
        let mut out = String::with_capacity(text.len());
        let mut end = 0;
        for captures in self.captures_iter(text).map_while(Result::ok) {
            let Some(whole) = captures.get(0) else { continue };
            out.push_str(&text[end..whole.start()]);
            out.push_str(&replacement(&captures));
            end = whole.end();
        }
        out.push_str(&text[end..]);
        out
    }
}

/// A capture group's text, `""` when it did not take part in the match.
pub fn group<'t>(captures: &Captures<'t, str>, index: usize) -> &'t str {
    captures.get(index).map_or("", |m| m.as_str())
}

pub fn is_js_space(c: char) -> bool {
    c == '\u{FEFF}' || (c.is_whitespace() && c != '\u{85}')
}

/// `String.prototype.trim`.
pub fn trim(text: &str) -> &str {
    text.trim_matches(is_js_space)
}

pub fn trim_start(text: &str) -> &str {
    text.trim_start_matches(is_js_space)
}

pub fn trim_end(text: &str) -> &str {
    text.trim_end_matches(is_js_space)
}

/// `text.replace(/\s+/g, ' ')`.
pub fn collapse_spaces(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_space = false;
    for c in text.chars() {
        let space = is_js_space(c);
        if !space {
            out.push(c);
        } else if !in_space {
            out.push(' ');
        }
        in_space = space;
    }
    out
}

/// `String.prototype.length`: UTF-16 code units.
pub fn utf16_len(text: &str) -> usize {
    text.chars().map(char::len_utf16).sum()
}

/// The first `max` UTF-16 code units, never cutting a character in half.
pub fn truncate_utf16(text: &str, max: usize) -> &str {
    let mut units = 0;
    for (at, c) in text.char_indices() {
        units += c.len_utf16();
        if units > max {
            return &text[..at];
        }
    }
    text
}

/// `encodeURIComponent`.
pub fn encode_uri_component(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multiline_anchors_accept_carriage_returns() {
        assert_eq!(js_regex("^b.*$", "m").remove_all("a\r\nbcd\r\nb"), "a\r\n\r\n");
        assert!(!js_regex("^b", "").test("a\nb"));
    }

    #[test]
    fn word_classes_are_ascii_like_in_javascript() {
        assert!(!js_regex(r"^\w$", "").test("é"));
        assert!(js_regex(r"\bvue\b", "").test("évue é"), "é is not a word character");
        assert!(!js_regex(r"^\d$", "").test("٣"));
    }

    #[test]
    fn whitespace_includes_the_byte_order_mark_but_not_next_line() {
        assert!(js_regex(r"^\s$", "").test("\u{FEFF}"));
        assert!(js_regex(r"^[\s]$", "").test("\u{A0}"));
        assert!(!js_regex(r"^\s$", "").test("\u{85}"));
        assert_eq!(trim("\u{FEFF} a \u{A0}"), "a");
        assert_eq!(collapse_spaces("a \n\u{A0} b"), "a b");
    }

    #[test]
    fn dots_stop_at_line_ends_unless_spelled_as_any_character() {
        assert!(!js_regex(r"a.b", "").test("a\nb"));
        assert!(js_regex(r"a[\s\S]b", "").test("a\nb"));
        assert!(js_regex(r"^a[\s\S]*?b$", "").test("a\n\nb"));
    }

    #[test]
    fn brackets_inside_classes_are_literal() {
        assert!(js_regex(r"^[^[\]]$", "").test("a"));
        assert!(!js_regex(r"^[^[\]]$", "").test("["));
    }

    #[test]
    fn lengths_count_utf16_units_and_cuts_respect_characters() {
        assert_eq!(utf16_len("é😀"), 3);
        assert_eq!(truncate_utf16("a😀b", 2), "a");
        assert_eq!(truncate_utf16("a😀b", 3), "a😀");
        assert_eq!(truncate_utf16("ab", 5), "ab");
    }

    #[test]
    fn uri_components_are_percent_encoded() {
        assert_eq!(encode_uri_component("TypeScript 5.0.md"), "TypeScript%205.0.md");
        assert_eq!(encode_uri_component("é/(x)"), "%C3%A9%2F(x)");
    }
}
