//! Minimal glob matching used by file nesting and badge rules.
//!
//! The supported syntax is the subset of VS Code's `minimatch` patterns that
//! the explorer needs:
//!
//! - `*` matches any characters except `/`; the first `*` of a pattern is the
//!   `${capture}` a nesting rule can reuse for its children;
//! - `**` matches any characters including `/`, and a leading `**/` may match
//!   zero directories (`**/*.rs` matches `main.rs`);
//! - `?` matches one character other than `/`;
//! - `{a,b}` alternation, including several groups in one pattern.
//!
//! Matching is ASCII case-insensitive, mirroring the explorer's name sorting.

/// One compiled pattern alternative.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Unit {
    Literal(char),
    /// `?`
    Any,
    /// `*`
    Star,
    /// `**`
    DoubleStar,
    /// `${capture}` — replaced by the parent rule's first `*` capture.
    Capture,
}

/// A successful match.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GlobMatch {
    /// Text consumed by the first `*`, when the pattern has one.
    pub capture: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Glob {
    alternatives: Vec<Vec<Unit>>,
}

impl Glob {
    /// Compile `pattern`. Returns `None` for an empty pattern.
    pub fn new(pattern: &str) -> Option<Self> {
        let pattern = pattern.trim();
        if pattern.is_empty() {
            return None;
        }
        let mut alternatives = Vec::new();
        for expanded in expand_braces(pattern) {
            alternatives.push(parse_units(&expanded));
        }
        if alternatives.is_empty() {
            None
        } else {
            Some(Self { alternatives })
        }
    }

    pub fn is_match(&self, text: &str) -> bool {
        self.find(text).is_some()
    }

    /// Match `text` and return the first `*` capture.
    pub fn find(&self, text: &str) -> Option<GlobMatch> {
        let chars: Vec<char> = text.chars().collect();
        self.run(&chars, None)
    }

    /// Match `text`, substituting a nesting rule's `${capture}`.
    pub fn matches_with_capture(&self, text: &str, capture: Option<&str>) -> bool {
        let chars: Vec<char> = text.chars().collect();
        let capture: Option<Vec<char>> = capture.map(|capture| capture.chars().collect());
        self.run(&chars, capture.as_deref()).is_some()
    }

    fn run(&self, text: &[char], capture: Option<&[char]>) -> Option<GlobMatch> {
        for alternative in &self.alternatives {
            let mut star = None;
            if match_units(alternative, 0, text, 0, capture, &mut star) {
                return Some(GlobMatch {
                    capture: star.map(|(start, end)| text[start..end].iter().collect()),
                });
            }
        }
        None
    }
}

/// Parse a hex color (`#rgb` or `#rrggbb`) into the `0xRRGGBB` value the theme
/// and renderer use.
pub fn parse_hex_color(text: &str) -> Option<u32> {
    let hex = text.trim().strip_prefix('#')?;
    let expanded = match hex.len() {
        3 => hex
            .chars()
            .flat_map(|character| [character, character])
            .collect::<String>(),
        6 => hex.to_string(),
        _ => return None,
    };
    u32::from_str_radix(&expanded, 16).ok()
}

fn match_units(
    units: &[Unit],
    unit_index: usize,
    text: &[char],
    text_index: usize,
    capture: Option<&[char]>,
    star: &mut Option<(usize, usize)>,
) -> bool {
    let Some(unit) = units.get(unit_index) else {
        return text_index == text.len();
    };
    match unit {
        Unit::Literal(expected) => {
            text_index < text.len()
                && eq_char(*expected, text[text_index])
                && match_units(units, unit_index + 1, text, text_index + 1, capture, star)
        }
        Unit::Any => {
            text_index < text.len()
                && text[text_index] != '/'
                && match_units(units, unit_index + 1, text, text_index + 1, capture, star)
        }
        Unit::Capture => {
            let Some(capture) = capture else {
                return false;
            };
            let end = text_index + capture.len();
            end <= text.len()
                && text[text_index..end]
                    .iter()
                    .zip(capture)
                    .all(|(actual, expected)| eq_char(*actual, *expected))
                && match_units(units, unit_index + 1, text, end, Some(capture), star)
        }
        Unit::Star => {
            // A star never crosses a path separator. Try the shortest match
            // first so `*.ts` captures `foo.bar` from `foo.bar.ts`.
            for end in text_index..=text.len() {
                if end > text_index && text[end - 1] == '/' {
                    break;
                }
                let recorded = *star;
                if star.is_none() {
                    *star = Some((text_index, end));
                }
                let rest = capture;
                if match_units(units, unit_index + 1, text, end, rest, star) {
                    return true;
                }
                *star = recorded;
            }
            false
        }
        Unit::DoubleStar => {
            // `**/` may match zero directories.
            if matches!(units.get(unit_index + 1), Some(Unit::Literal('/'))) {
                let recorded = *star;
                if match_units(units, unit_index + 2, text, text_index, capture, star) {
                    return true;
                }
                *star = recorded;
            }
            for end in text_index..=text.len() {
                if match_units(units, unit_index + 1, text, end, capture, star) {
                    return true;
                }
            }
            false
        }
    }
}

fn eq_char(a: char, b: char) -> bool {
    a.eq_ignore_ascii_case(&b)
}

fn parse_units(pattern: &str) -> Vec<Unit> {
    let chars: Vec<char> = pattern.chars().collect();
    let mut units = Vec::with_capacity(chars.len());
    let mut index = 0;
    while index < chars.len() {
        let character = chars[index];
        if character == '$' && starts_with_capture(&chars[index..]) {
            units.push(Unit::Capture);
            index += CAPTURE.len();
        } else if character == '*' && chars.get(index + 1) == Some(&'*') {
            units.push(Unit::DoubleStar);
            index += 2;
        } else if character == '*' {
            units.push(Unit::Star);
            index += 1;
        } else if character == '?' {
            units.push(Unit::Any);
            index += 1;
        } else {
            units.push(Unit::Literal(character));
            index += 1;
        }
    }
    units
}

const CAPTURE: &str = "${capture}";

fn starts_with_capture(chars: &[char]) -> bool {
    let capture: Vec<char> = CAPTURE.chars().collect();
    chars.len() >= capture.len() && chars[..capture.len()] == capture[..]
}

fn expand_braces(pattern: &str) -> Vec<String> {
    let Some(open) = find_brace(pattern) else {
        return vec![pattern.to_string()];
    };
    let Some(close) = matching_brace(pattern, open) else {
        return vec![pattern.to_string()];
    };
    let prefix = &pattern[..open];
    let suffix = &pattern[close + 1..];
    let inner = &pattern[open + 1..close];
    let mut expanded = Vec::new();
    for option in split_top_level(inner) {
        expanded.extend(expand_braces(&format!("{prefix}{option}{suffix}")));
    }
    expanded
}

/// The first `{` that is not part of `${capture}`.
fn find_brace(pattern: &str) -> Option<usize> {
    let bytes = pattern.as_bytes();
    (0..bytes.len()).find(|&index| bytes[index] == b'{' && !(index > 0 && bytes[index - 1] == b'$'))
}

fn matching_brace(pattern: &str, open: usize) -> Option<usize> {
    let mut depth = 0usize;
    let mut escaped = false;
    for (index, character) in pattern.char_indices().skip_while(|(i, _)| *i < open) {
        if escaped {
            escaped = false;
            continue;
        }
        match character {
            '\\' => escaped = true,
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(index);
                }
            }
            _ => {}
        }
    }
    None
}

fn split_top_level(inner: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut depth = 0usize;
    let mut start = 0usize;
    for (index, character) in inner.char_indices() {
        match character {
            '{' => depth += 1,
            '}' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                parts.push(&inner[start..index]);
                start = index + 1;
            }
            _ => {}
        }
    }
    parts.push(&inner[start..]);
    parts
}

#[cfg(test)]
mod tests {
    use super::*;

    fn glob(pattern: &str) -> Glob {
        Glob::new(pattern).expect("pattern compiles")
    }

    #[test]
    fn star_matches_inside_one_segment() {
        let pattern = glob("*.ts");
        assert!(pattern.is_match("foo.ts"));
        assert!(!pattern.is_match("foo.tsx"));
        assert!(!pattern.is_match("src/foo.ts"));
        assert_eq!(
            pattern.find("foo.bar.ts").and_then(|found| found.capture),
            Some("foo.bar".to_string())
        );
    }

    #[test]
    fn child_patterns_use_the_parent_capture() {
        let pattern = glob("${capture}.js");
        assert!(pattern.matches_with_capture("foo.js", Some("foo")));
        assert!(!pattern.matches_with_capture("foo.js", Some("bar")));
        assert!(!pattern.matches_with_capture("foo.js", None));
    }

    #[test]
    fn double_star_matches_across_segments_and_may_be_empty() {
        let pattern = glob("**/*.rs");
        assert!(pattern.is_match("src/main.rs"));
        assert!(pattern.is_match("main.rs"));
        assert!(!pattern.is_match("src/main.ts"));
    }

    #[test]
    fn question_mark_matches_one_character() {
        let pattern = glob("?.md");
        assert!(pattern.is_match("a.md"));
        assert!(!pattern.is_match("ab.md"));
        assert!(!pattern.is_match("/.md"));
    }

    #[test]
    fn braces_alternate() {
        let pattern = glob("{package-lock,bun}.{json,lockb}");
        assert!(pattern.is_match("package-lock.json"));
        assert!(pattern.is_match("bun.lockb"));
        assert!(!pattern.is_match("package.json"));
    }

    #[test]
    fn matching_is_case_insensitive() {
        assert!(glob("*.TS").is_match("Foo.ts"));
        assert!(glob("README*").is_match("readme.md"));
    }

    #[test]
    fn empty_patterns_never_match() {
        assert!(Glob::new("   ").is_none());
        assert!(!glob("*.rs").is_match(""));
    }

    #[test]
    fn hex_colors_parse() {
        assert_eq!(parse_hex_color("#ff8800"), Some(0xff8800));
        assert_eq!(parse_hex_color(" #F80 "), Some(0xff8800));
        assert_eq!(parse_hex_color("ff8800"), None);
        assert_eq!(parse_hex_color("#ff88"), None);
        assert_eq!(parse_hex_color("#gggggg"), None);
    }
}
