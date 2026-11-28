//! A deliberately small syntax scanner: fenced code blocks in the Markdown
//! preview, diff text, and the editor's main buffer.
//!
//! This is not a parser. It recognises comments, strings, numbers and a modest
//! word list per language family, which is enough for code to read as code
//! without pulling in a grammar for every language. Anything it does not
//! recognise keeps the caller's base colour. It works one line at a time, so a
//! block comment or a multi-line string does not carry its state to the next
//! line; that is the trade for having no dependency and no incremental parser.
//!
//! Colours come from the theme's `[syntax]` section (resolved in `cob-theme`
//! even when a theme omits it), so this module never holds a colour literal.

use std::ops::Range;

use cob_theme::SyntaxToken;

/// The language families the scanner can tell apart from a fence info string
/// or a file extension. Keeping the list small is deliberate: an unknown
/// language simply renders without token colours.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lang {
    Rust,
    Python,
    Shell,
    /// C-style: `//` comments and `"`/`'` strings (C, C++, Java, Go, JS, TS…).
    CFamily,
    Json,
    Toml,
    /// SQL: `--` comments, apostrophe strings, and a keyword/type word list.
    Sql,
    /// Markdown is line-shaped: headings, fences, block quotes and inline code
    /// are all this scanner has rules for.
    Markdown,
}

impl Lang {
    /// A Markdown fence info string, e.g. `rust`, `python`, `bash {1,3}`.
    pub fn from_hint(hint: &str) -> Option<Self> {
        let name = hint
            .trim()
            .split(|c: char| c.is_whitespace() || c == '{' || c == ',' || c == ';')
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        Self::from_name(&name)
    }

    /// A file path, e.g. `src/main.rs`.
    pub fn from_path(path: &str) -> Option<Self> {
        let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
        let (stem, extension) = name.rsplit_once('.')?;
        // Dotfiles (`.gitignore`) and bare names have no language.
        if stem.is_empty() {
            return None;
        }
        let extension = extension.to_ascii_lowercase();
        Self::from_extension(&extension)
    }

    fn from_name(name: &str) -> Option<Self> {
        match name {
            "rust" => Some(Self::Rust),
            "python" | "python3" => Some(Self::Python),
            "bash" | "shell" | "console" | "shell-session" => Some(Self::Shell),
            "sql" => Some(Self::Sql),
            "markdown" | "md" => Some(Self::Markdown),
            _ => Self::from_extension(name),
        }
    }

    fn from_extension(extension: &str) -> Option<Self> {
        match extension {
            "rs" => Some(Self::Rust),
            "py" | "pyi" => Some(Self::Python),
            "sh" | "bash" | "zsh" | "fish" => Some(Self::Shell),
            "json" | "jsonc" => Some(Self::Json),
            "toml" | "ini" | "conf" | "cfg" => Some(Self::Toml),
            "sql" => Some(Self::Sql),
            "md" | "markdown" | "mdown" | "mkd" => Some(Self::Markdown),
            _ => extension_family(extension),
        }
    }

    /// The marker that starts a line comment, or `""` when the language has
    /// none (JSON).
    fn line_comment(self) -> &'static str {
        match self {
            Self::Rust | Self::CFamily => "//",
            Self::Python | Self::Shell | Self::Toml => "#",
            Self::Sql => "--",
            Self::Json | Self::Markdown => "",
        }
    }

    /// Words this language types beyond the shared [`TYPES`] list.
    fn extra_types(self) -> &'static [&'static str] {
        match self {
            Self::Sql => SQL_TYPES,
            _ => &[],
        }
    }

    fn keywords(self) -> &'static [&'static str] {
        match self {
            Self::Rust => &[
                "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else",
                "enum", "extern", "fn", "for", "if", "impl", "in", "let", "loop", "match", "mod",
                "move", "mut", "pub", "ref", "return", "static", "struct", "super", "trait",
                "type", "unsafe", "use", "where", "while",
            ],
            Self::Python => &[
                "and", "as", "assert", "async", "await", "break", "class", "continue", "def",
                "del", "elif", "else", "except", "finally", "for", "from", "global", "if",
                "import", "in", "is", "lambda", "nonlocal", "not", "or", "pass", "raise", "return",
                "try", "while", "with", "yield",
            ],
            Self::Shell => &[
                "case", "cd", "do", "done", "echo", "elif", "else", "esac", "export", "fi", "for",
                "function", "if", "in", "local", "readonly", "return", "set", "then", "unset",
                "while",
            ],
            Self::CFamily => &[
                "abstract",
                "as",
                "async",
                "await",
                "break",
                "case",
                "catch",
                "class",
                "const",
                "continue",
                "default",
                "do",
                "else",
                "enum",
                "export",
                "extends",
                "extern",
                "final",
                "finally",
                "for",
                "func",
                "function",
                "go",
                "if",
                "implements",
                "import",
                "in",
                "instanceof",
                "interface",
                "let",
                "new",
                "package",
                "private",
                "protected",
                "public",
                "range",
                "return",
                "static",
                "struct",
                "switch",
                "throw",
                "try",
                "type",
                "typedef",
                "union",
                "unsafe",
                "var",
                "void",
                "while",
            ],
            Self::Sql => &[
                "add",
                "all",
                "alter",
                "and",
                "any",
                "as",
                "asc",
                "begin",
                "between",
                "by",
                "case",
                "check",
                "column",
                "commit",
                "constraint",
                "create",
                "cross",
                "database",
                "default",
                "delete",
                "desc",
                "distinct",
                "drop",
                "else",
                "end",
                "except",
                "exists",
                "foreign",
                "from",
                "full",
                "grant",
                "group",
                "having",
                "if",
                "in",
                "index",
                "inner",
                "insert",
                "into",
                "is",
                "join",
                "key",
                "left",
                "like",
                "limit",
                "not",
                "offset",
                "on",
                "or",
                "order",
                "outer",
                "primary",
                "references",
                "right",
                "rollback",
                "select",
                "set",
                "table",
                "then",
                "union",
                "unique",
                "update",
                "values",
                "view",
                "when",
                "where",
                "with",
            ],
            Self::Json | Self::Toml | Self::Markdown => &[],
        }
    }
}

/// SQL's common column types. They are kept out of [`TYPES`] because those are
/// checked for every language (`text`, `date` and `time` are ordinary
/// identifiers elsewhere).
const SQL_TYPES: &[&str] = &[
    "bigint",
    "binary",
    "blob",
    "boolean",
    "char",
    "date",
    "datetime",
    "decimal",
    "double",
    "float",
    "int",
    "integer",
    "json",
    "jsonb",
    "numeric",
    "real",
    "serial",
    "smallint",
    "text",
    "time",
    "timestamp",
    "tinyint",
    "uuid",
    "varchar",
];

fn extension_family(name: &str) -> Option<Lang> {
    match name {
        "c" | "h" | "cc" | "cpp" | "cxx" | "hpp" | "hh" | "js" | "jsx" | "mjs" | "cjs" | "ts"
        | "tsx" | "java" | "kt" | "kts" | "go" | "cs" | "swift" | "m" | "mm" | "scala" | "dart"
        | "zig" => Some(Lang::CFamily),
        _ => None,
    }
}

/// Built-in scalar types. Checked before keywords so `void` / `bool` read as
/// types even in a language that lists them as words.
const TYPES: &[&str] = &[
    "bool", "byte", "char", "double", "f32", "f64", "float", "i8", "i16", "i32", "i64", "i128",
    "int", "isize", "long", "short", "str", "string", "u8", "u16", "u32", "u64", "u128", "usize",
    "void",
];

/// Literals that are not keywords but read the same way in most languages.
const CONSTANTS: &[&str] = &[
    "true",
    "false",
    "null",
    "nil",
    "None",
    "True",
    "False",
    "undefined",
];

/// Label `text` with token classes. Ranges are sorted and non-overlapping;
/// `text` itself is never modified.
pub fn scan_line(text: &str, lang: Lang) -> Vec<(Range<usize>, SyntaxToken)> {
    if lang == Lang::Markdown {
        return scan_markdown(text);
    }
    // A `[table]` / `[[array]]` header is the TOML section: it reads like a
    // type, and colouring it stops a long table file from looking flat.
    if lang == Lang::Toml
        && let Some(header) = toml_table_header(text)
    {
        return vec![(header, SyntaxToken::Type)];
    }
    let mut spans = Vec::new();
    let comment = lang.line_comment();
    let mut index = 0;
    while index < text.len() {
        let rest = &text[index..];
        if !comment.is_empty() && rest.starts_with(comment) {
            spans.push((index..text.len(), SyntaxToken::Comment));
            break;
        }
        let ch = rest.chars().next().expect("rest is non-empty");
        if ch == '\'' && lang == Lang::Rust {
            // In Rust an apostrophe is usually a lifetime (`&'a str`), not a
            // string; only a short, closed literal is a char.
            match scan_rust_char(text, index) {
                Some(end) => {
                    spans.push((index..end, SyntaxToken::String));
                    index = end;
                }
                None => index += 1,
            }
            continue;
        }
        if ch == '"' || ch == '\'' || (ch == '`' && !matches!(lang, Lang::Json)) {
            let end = scan_quoted(text, index, ch);
            spans.push((index..end, SyntaxToken::String));
            index = end;
            continue;
        }
        if ch.is_ascii_digit() {
            let end = scan_number(text, index);
            spans.push((index..end, SyntaxToken::Number));
            index = end;
            continue;
        }
        if is_ident_start(ch) {
            let end = scan_ident(text, index);
            let token = if lang == Lang::Sql {
                // SQL table names are often followed by a spaced `(`; only a
                // call with no gap between name and parenthesis is a function.
                classify_sql(&text[index..end], &text[end..])
            } else {
                classify(&text[index..end], text[end..].trim_start(), lang)
            };
            if let Some(token) = token {
                spans.push((index..end, token));
            }
            index = end;
            continue;
        }
        index += ch.len_utf8();
    }
    spans
}

/// The byte range of a TOML table header (`[a.b]`, `[[items]]`), trimmed of
/// surrounding whitespace, or `None` for an ordinary line.
fn toml_table_header(text: &str) -> Option<Range<usize>> {
    let trimmed = text.trim();
    if trimmed.len() >= 2 && trimmed.starts_with('[') && trimmed.ends_with(']') {
        let start = text.len() - text.trim_start().len();
        Some(start..start + trimmed.len())
    } else {
        None
    }
}

/// Markdown, one line at a time: a heading is a keyword, a fence or a block
/// quote marker is a comment, and an inline code span is a string. Everything
/// else is left to the base colour; emphasis and links are not recognised.
fn scan_markdown(text: &str) -> Vec<(Range<usize>, SyntaxToken)> {
    let leading = text.len() - text.trim_start_matches(' ').len();
    let trimmed = &text[leading..];
    // Up to six `#` followed by a space (or ending the line) is an ATX heading.
    let hashes = trimmed.bytes().take_while(|byte| *byte == b'#').count();
    if (1..=6).contains(&hashes) && trimmed[hashes..].chars().next().is_none_or(|ch| ch == ' ') {
        return vec![(leading..text.len(), SyntaxToken::Keyword)];
    }
    if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
        return vec![(leading..text.len(), SyntaxToken::Comment)];
    }
    let mut spans = Vec::new();
    let mut index = leading;
    // A block quote's marker(s), so quoted text reads as a comment without
    // colouring the prose after them.
    while text[index..].starts_with('>') {
        spans.push((index..index + 1, SyntaxToken::Comment));
        index += 1;
        if text[index..].starts_with(' ') {
            index += 1;
        }
    }
    while index < text.len() {
        if text[index..].starts_with('`') {
            let run = text[index..]
                .bytes()
                .take_while(|byte| *byte == b'`')
                .count();
            let content = index + run;
            let end = find_backtick_run(text, content, run)
                .map(|start| start + run)
                .unwrap_or(text.len());
            spans.push((index..end, SyntaxToken::String));
            index = end;
            continue;
        }
        index += text[index..].chars().next().map_or(1, char::len_utf8);
    }
    spans
}

/// The start of the first backtick run of exactly `run` backticks at or after
/// `from`, which closes an inline code span.
fn find_backtick_run(text: &str, from: usize, run: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut index = from;
    while index < bytes.len() {
        if bytes[index] == b'`' {
            let start = index;
            while index < bytes.len() && bytes[index] == b'`' {
                index += 1;
            }
            if index - start == run {
                return Some(start);
            }
        } else {
            index += 1;
        }
    }
    None
}

fn classify(word: &str, after: &str, lang: Lang) -> Option<SyntaxToken> {
    if CONSTANTS.contains(&word) {
        return Some(SyntaxToken::Constant);
    }
    if TYPES.contains(&word) {
        return Some(SyntaxToken::Type);
    }
    if lang.keywords().contains(&word) {
        return Some(SyntaxToken::Keyword);
    }
    // A call, including a Rust macro: `f(`, `vec![`, `println!(`.
    if after.starts_with('(')
        || (lang == Lang::Rust && (after.starts_with("![") || after.starts_with("!(")))
    {
        return Some(SyntaxToken::Function);
    }
    let mut chars = word.chars();
    if chars.next().is_some_and(char::is_uppercase) && word.chars().all(is_ident_char) {
        return Some(SyntaxToken::Type);
    }
    None
}

/// SQL keywords and types are case-insensitive (`select` and `SELECT` are the
/// same word), so its word list is matched on the lowercased identifier. The
/// uppercase-means-type rule does not apply: table names are often uppercase.
fn classify_sql(word: &str, after: &str) -> Option<SyntaxToken> {
    let lower = word.to_ascii_lowercase();
    if matches!(lower.as_str(), "null" | "true" | "false") {
        return Some(SyntaxToken::Constant);
    }
    if Lang::Sql.extra_types().contains(&lower.as_str()) {
        return Some(SyntaxToken::Type);
    }
    if Lang::Sql.keywords().contains(&lower.as_str()) {
        return Some(SyntaxToken::Keyword);
    }
    // `COUNT(` / `NOW(`: a call is a function, as in the other languages.
    after.starts_with('(').then_some(SyntaxToken::Function)
}

fn is_ident_start(ch: char) -> bool {
    ch == '_' || ch.is_alphabetic()
}

fn is_ident_char(ch: char) -> bool {
    ch == '_' || ch.is_alphanumeric()
}

fn scan_ident(text: &str, start: usize) -> usize {
    for (offset, ch) in text[start..].char_indices() {
        let first = offset == 0;
        if (first && !is_ident_start(ch)) || (!first && !is_ident_char(ch)) {
            return start + offset;
        }
    }
    text.len()
}

fn scan_number(text: &str, start: usize) -> usize {
    let bytes = text.as_bytes();
    let mut index = start;
    let hex = bytes[index..].starts_with(b"0x") || bytes[index..].starts_with(b"0X");
    if hex {
        index += 2;
    }
    while index < bytes.len() {
        let byte = bytes[index];
        let allowed = if hex {
            byte.is_ascii_hexdigit() || byte == b'_'
        } else {
            byte.is_ascii_digit() || byte == b'_'
        };
        if allowed {
            index += 1;
            continue;
        }
        // A decimal point only belongs to the number when a digit follows;
        // otherwise it is a method call (`1.max(2)`).
        if !hex && byte == b'.' && bytes.get(index + 1).is_some_and(u8::is_ascii_digit) {
            index += 1;
            continue;
        }
        // `1e6` / `1E-6`, but not an identifier that merely starts with `e`.
        if !hex && (byte == b'e' || byte == b'E') {
            let mut next = index + 1;
            if bytes.get(next).is_some_and(|b| *b == b'+' || *b == b'-') {
                next += 1;
            }
            if bytes.get(next).is_some_and(u8::is_ascii_digit) {
                index = next;
                continue;
            }
        }
        break;
    }
    index
}

/// The end offset of a Rust char literal (`'x'`, `'\n'`, `'\u{1F600}'`), or
/// `None` when the apostrophe starts a lifetime such as `'a` / `'static`.
fn scan_rust_char(text: &str, start: usize) -> Option<usize> {
    let mut escaped = false;
    for (offset, ch) in text[start + 1..].char_indices() {
        // A real char literal is short; a lifetime never closes at all.
        if offset > 12 {
            return None;
        }
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' => escaped = true,
            '\'' => return Some(start + 1 + offset + 1),
            c if c.is_whitespace() => return None,
            _ => {}
        }
    }
    None
}

/// The end offset (exclusive) of a quoted literal starting at `start`. An
/// unterminated literal runs to the end of the line, which is what a partial
/// diff or a broken snippet looks like.
fn scan_quoted(text: &str, start: usize, quote: char) -> usize {
    let mut escaped = false;
    for (offset, ch) in text[start + quote.len_utf8()..].char_indices() {
        let offset = start + quote.len_utf8() + offset;
        if escaped {
            escaped = false;
            continue;
        }
        if ch == '\\' {
            escaped = true;
            continue;
        }
        if ch == quote {
            return offset + ch.len_utf8();
        }
    }
    text.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(text: &str, lang: Lang) -> Vec<(Range<usize>, SyntaxToken)> {
        scan_line(text, lang)
    }

    fn tokens(text: &str) -> Vec<(&str, SyntaxToken)> {
        kinds(text, Lang::Rust)
            .into_iter()
            .map(|(range, token)| (&text[range], token))
            .collect()
    }

    #[test]
    fn rust_keywords_strings_and_comments_are_labelled() {
        assert_eq!(
            tokens(r#"let x = "hi"; // note"#),
            vec![
                ("let", SyntaxToken::Keyword),
                ("\"hi\"", SyntaxToken::String),
                ("// note", SyntaxToken::Comment),
            ]
        );
    }

    #[test]
    fn a_comment_marker_inside_a_string_is_not_a_comment() {
        assert_eq!(
            tokens(r##"let url = "https://example.com";"##),
            vec![
                ("let", SyntaxToken::Keyword),
                ("\"https://example.com\"", SyntaxToken::String),
            ]
        );
    }

    #[test]
    fn calls_types_and_numbers_are_told_apart() {
        assert_eq!(
            tokens("let v: Vec<u8> = vec![1, 0xff, 3.5];"),
            vec![
                ("let", SyntaxToken::Keyword),
                ("Vec", SyntaxToken::Type),
                ("u8", SyntaxToken::Type),
                ("vec", SyntaxToken::Function),
                ("1", SyntaxToken::Number),
                ("0xff", SyntaxToken::Number),
                ("3.5", SyntaxToken::Number),
            ]
        );
    }

    #[test]
    fn rust_lifetimes_are_not_strings() {
        assert_eq!(
            tokens("fn f<'a>(x: &'a str) -> &'a str { x }"),
            vec![
                ("fn", SyntaxToken::Keyword),
                ("str", SyntaxToken::Type),
                ("str", SyntaxToken::Type),
            ]
        );
        assert_eq!(
            tokens("let c = 'x'; let q = '\\n';"),
            vec![
                ("let", SyntaxToken::Keyword),
                ("'x'", SyntaxToken::String),
                ("let", SyntaxToken::Keyword),
                ("'\\n'", SyntaxToken::String),
            ]
        );
    }

    #[test]
    fn python_and_shell_use_hash_comments() {
        assert_eq!(
            kinds("def load(path): # read it", Lang::Python),
            vec![
                (0..3, SyntaxToken::Keyword),
                (4..8, SyntaxToken::Function),
                (16..25, SyntaxToken::Comment),
            ]
        );
        assert_eq!(
            kinds("echo \"$HOME\" # print", Lang::Shell),
            vec![
                (0..4, SyntaxToken::Keyword),
                (5..12, SyntaxToken::String),
                (13..20, SyntaxToken::Comment),
            ]
        );
    }

    #[test]
    fn json_has_no_comments_and_no_backtick_strings() {
        assert_eq!(kinds("{\"a\": 1} // nope", Lang::Json).len(), 2);
        assert_eq!(
            kinds("{\"a\": 1}", Lang::Json),
            vec![(1..4, SyntaxToken::String), (6..7, SyntaxToken::Number),]
        );
    }

    #[test]
    fn non_code_text_produces_no_spans() {
        assert!(kinds("这是一段普通文字，没有任何 token。", Lang::CFamily).is_empty());
        assert!(kinds("", Lang::Rust).is_empty());
    }

    #[test]
    fn the_language_comes_from_the_fence_or_the_extension() {
        assert_eq!(Lang::from_hint("rust"), Some(Lang::Rust));
        assert_eq!(Lang::from_hint(" bash {1,3}"), Some(Lang::Shell));
        assert_eq!(Lang::from_hint("text"), None);
        assert_eq!(Lang::from_hint(""), None);
        assert_eq!(Lang::from_hint("sql"), Some(Lang::Sql));
        assert_eq!(Lang::from_hint("markdown"), Some(Lang::Markdown));
        assert_eq!(Lang::from_path("src/main.rs"), Some(Lang::Rust));
        assert_eq!(Lang::from_path(r"C:\work\app.ts"), Some(Lang::CFamily));
        assert_eq!(Lang::from_path("Cargo.toml"), Some(Lang::Toml));
        assert_eq!(Lang::from_path("migrations/01_init.sql"), Some(Lang::Sql));
        assert_eq!(Lang::from_path("docs/README.md"), Some(Lang::Markdown));
        assert_eq!(Lang::from_path("README"), None);
        assert_eq!(Lang::from_path(".gitignore"), None);
        assert_eq!(Lang::from_path("archive.tar.gz"), None);
    }

    #[test]
    fn sql_keywords_types_and_comments_are_labelled() {
        assert_eq!(
            kinds("SELECT id FROM users -- all", Lang::Sql),
            vec![
                (0..6, SyntaxToken::Keyword),
                (10..14, SyntaxToken::Keyword),
                (21..27, SyntaxToken::Comment),
            ]
        );
        assert_eq!(
            kinds(
                "CREATE TABLE t (name VARCHAR(40), n integer NOT NULL);",
                Lang::Sql
            ),
            vec![
                (0..6, SyntaxToken::Keyword),
                (7..12, SyntaxToken::Keyword),
                (21..28, SyntaxToken::Type),
                (29..31, SyntaxToken::Number),
                (36..43, SyntaxToken::Type),
                (44..47, SyntaxToken::Keyword),
                (48..52, SyntaxToken::Constant),
            ]
        );
        // An apostrophe string is a string, not the start of a comment.
        assert_eq!(
            kinds("WHERE name = 'it''s'", Lang::Sql),
            vec![
                (0..5, SyntaxToken::Keyword),
                (13..17, SyntaxToken::String),
                (17..20, SyntaxToken::String),
            ]
        );
    }

    #[test]
    fn toml_table_headers_read_as_types() {
        assert_eq!(
            kinds("[material]", Lang::Toml),
            vec![(0..10, SyntaxToken::Type)]
        );
        assert_eq!(
            kinds("  [[items]]  ", Lang::Toml),
            vec![(2..11, SyntaxToken::Type)]
        );
        // A value line keeps the ordinary key/value scanning.
        assert_eq!(kinds("window_alpha = 0.78", Lang::Toml).len(), 1);
    }

    #[test]
    fn markdown_headings_fences_quotes_and_inline_code() {
        assert_eq!(
            kinds("## Notes", Lang::Markdown),
            vec![(0..8, SyntaxToken::Keyword)]
        );
        assert_eq!(
            kinds("```rust", Lang::Markdown),
            vec![(0..7, SyntaxToken::Comment)]
        );
        assert_eq!(
            kinds("> quoted `x`", Lang::Markdown),
            vec![(0..1, SyntaxToken::Comment), (9..12, SyntaxToken::String),]
        );
        // Not a heading: no space after the hashes.
        assert!(kinds("#hashtag", Lang::Markdown).is_empty());
        // An unterminated inline code span runs to the end of the line.
        assert_eq!(
            kinds("a `b", Lang::Markdown),
            vec![(2..4, SyntaxToken::String)]
        );
    }

    #[test]
    fn spans_are_sorted_non_overlapping_and_on_char_boundaries() {
        let text = r#"fn f(x: &str) -> String { format!("{x} // not a comment") }"#;
        let spans = scan_line(text, Lang::Rust);
        let mut previous_end = 0;
        for (range, _) in &spans {
            assert!(range.start >= previous_end, "{spans:?}");
            assert!(text.is_char_boundary(range.start));
            assert!(text.is_char_boundary(range.end));
            previous_end = range.end;
        }
    }
}
