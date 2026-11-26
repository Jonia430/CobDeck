//! Pretty-printing for JSON documents opened in the editor.
//!
//! The editor needs readable JSON without a deserialize/serialize round trip:
//! `serde_json::Value` sorts object keys and rewrites number literals, so a
//! format command would silently reorder the user's file. This walker only
//! changes the whitespace between tokens and copies every other byte, then
//! validates the input with serde_json so malformed text is refused instead of
//! producing a half-indented buffer. Both JSON syntax errors and trailing
//! garbage are reported through [`JsonFormatError`].

use serde::Deserialize;

/// Why [`pretty_json`] refused a buffer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JsonFormatError {
    /// serde_json's message; for syntax errors it carries the line and column.
    pub message: String,
}

impl std::fmt::Display for JsonFormatError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for JsonFormatError {}

/// Two spaces per nesting level. This is the shape most editors produce for
/// JSON and it keeps deep documents inside a narrow editor column.
const INDENT: &str = "  ";

/// Indent a JSON document for reading, without changing its content.
///
/// Key order, number spelling and string bytes are preserved; only whitespace
/// between tokens is rewritten. An already-formatted document comes back
/// unchanged apart from a trailing newline, which is kept when the input has
/// one so saving the buffer does not drop it.
pub fn pretty_json(input: &str) -> Result<String, JsonFormatError> {
    // Validate first: the walker below only tracks strings and brackets, so it
    // must never be trusted with malformed input.
    let mut deserializer = serde_json::Deserializer::from_str(input);
    serde::de::IgnoredAny::deserialize(&mut deserializer).map_err(|error| JsonFormatError {
        message: error.to_string(),
    })?;
    deserializer.end().map_err(|error| JsonFormatError {
        message: error.to_string(),
    })?;
    Ok(format_tokens(input))
}

/// Re-indent the tokens of `input`, which must already be valid JSON.
fn format_tokens(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + input.len() / 4);
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    // Close character of an empty container that was just written (`}` for
    // `{}`). The matching close consumes it so the pair stays compact instead
    // of spanning three lines.
    let mut empty_close: Option<char> = None;

    for (offset, ch) in input.char_indices() {
        if in_string {
            out.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        match ch {
            '"' => {
                in_string = true;
                out.push(ch);
            }
            '{' | '[' => {
                out.push(ch);
                let close = if ch == '{' { '}' } else { ']' };
                if next_non_whitespace(input, offset + ch.len_utf8()) == Some(close) {
                    empty_close = Some(close);
                } else {
                    depth += 1;
                    newline_indent(&mut out, depth);
                }
            }
            '}' | ']' => {
                if empty_close == Some(ch) {
                    empty_close = None;
                } else {
                    depth = depth.saturating_sub(1);
                    newline_indent(&mut out, depth);
                }
                out.push(ch);
            }
            ',' => {
                out.push(ch);
                newline_indent(&mut out, depth);
            }
            ':' => {
                out.push(ch);
                out.push(' ');
            }
            _ if ch.is_whitespace() => {}
            _ => out.push(ch),
        }
    }

    if input.ends_with('\n') {
        out.push('\n');
    }
    out
}

fn next_non_whitespace(input: &str, from: usize) -> Option<char> {
    input[from..].chars().find(|ch| !ch.is_whitespace())
}

fn newline_indent(out: &mut String, depth: usize) {
    out.push('\n');
    for _ in 0..depth {
        out.push_str(INDENT);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn minified_document_is_indented() {
        let input = r#"{"a":1,"b":[true,null,"x"]}"#;
        assert_eq!(
            pretty_json(input).unwrap(),
            "{\n  \"a\": 1,\n  \"b\": [\n    true,\n    null,\n    \"x\"\n  ]\n}"
        );
    }

    #[test]
    fn key_order_and_number_spelling_are_preserved() {
        let input = r#"{"z":1e5,"a":0.10,"n":-0.0}"#;
        assert_eq!(
            pretty_json(input).unwrap(),
            "{\n  \"z\": 1e5,\n  \"a\": 0.10,\n  \"n\": -0.0\n}"
        );
    }

    #[test]
    fn strings_keep_braces_escapes_and_spacing() {
        let input = r#"{"k":"a, b: {c} \\ \"d\" [e]"}"#;
        let formatted = pretty_json(input).unwrap();
        assert!(formatted.contains(r#""a, b: {c} \\ \"d\" [e]""#));
    }

    #[test]
    fn empty_containers_stay_compact() {
        assert_eq!(pretty_json("[]").unwrap(), "[]");
        assert_eq!(pretty_json("{}").unwrap(), "{}");
        assert_eq!(
            pretty_json(r#"{"a":[],"b":{}}"#).unwrap(),
            "{\n  \"a\": [],\n  \"b\": {}\n}"
        );
    }

    #[test]
    fn nested_empty_containers_indent_around_their_parent() {
        assert_eq!(pretty_json("[[],{}]").unwrap(), "[\n  [],\n  {}\n]");
    }

    #[test]
    fn trailing_newline_is_kept() {
        assert_eq!(pretty_json("{}\n").unwrap(), "{}\n");
        assert_eq!(pretty_json("[]").unwrap(), "[]");
    }

    #[test]
    fn formatted_input_is_returned_unchanged() {
        let formatted = "{\n  \"a\": 1\n}";
        assert_eq!(pretty_json(formatted).unwrap(), formatted);
    }

    #[test]
    fn invalid_json_is_refused() {
        assert!(pretty_json("").is_err());
        assert!(pretty_json(r#"{"a": }"#).is_err());
        assert!(pretty_json(r#"{"a":1} trailing"#).is_err());
        // Comments and trailing commas are JSONC, not JSON.
        assert!(pretty_json("// note\n{}").is_err());
        assert!(pretty_json(r#"{"a":1,}"#).is_err());
    }
}
