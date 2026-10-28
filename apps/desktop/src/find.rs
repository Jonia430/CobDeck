//! Matching for the editor's find/replace bar.
//!
//! The search itself is deliberately plain text (no regex), with optional case
//! sensitivity and whole-word matching, which is what the editor's UI offers.

use std::ops::Range;

use gpui::{HighlightStyle, Hsla, rgb};

use crate::theme;

/// A guard so a search for an empty-ish string in a huge file cannot build an
/// unbounded match list.
pub const MAX_FIND_MATCHES: usize = 10_000;

/// All occurrences of `query` in `text`, as byte ranges.
pub fn find_matches(
    text: &str,
    query: &str,
    case_sensitive: bool,
    whole_word: bool,
    regex: bool,
) -> Vec<Range<usize>> {
    if query.is_empty() || text.is_empty() {
        return Vec::new();
    }
    if regex {
        return scan_regex(text, query, case_sensitive, whole_word);
    }
    if case_sensitive {
        return scan(text, query, whole_word, text);
    }
    let lowered = text.to_lowercase();
    if lowered.len() == text.len() {
        // Offsets in the lowercased copy line up with the original, which lets
        // the fast substring scan be reused.
        return scan(&lowered, &query.to_lowercase(), whole_word, text);
    }
    scan_ignore_case(text, query, whole_word)
}

fn scan_regex(
    text: &str,
    query: &str,
    case_sensitive: bool,
    whole_word: bool,
) -> Vec<Range<usize>> {
    let pattern = if whole_word {
        format!(r"\b(?:{query})\b")
    } else {
        query.to_string()
    };
    let Ok(regex) = regex::RegexBuilder::new(&pattern)
        .case_insensitive(!case_sensitive)
        .size_limit(2 * 1024 * 1024)
        .build()
    else {
        return Vec::new();
    };
    regex
        .find_iter(text)
        .take(MAX_FIND_MATCHES)
        .map(|matched| matched.start()..matched.end())
        .collect()
}

fn scan(haystack: &str, needle: &str, whole_word: bool, original: &str) -> Vec<Range<usize>> {
    let mut matches = Vec::new();
    if needle.is_empty() || needle.len() > haystack.len() {
        return matches;
    }
    let mut from = 0;
    while from + needle.len() <= haystack.len() {
        let Some(offset) = haystack[from..].find(needle) else {
            break;
        };
        let start = from + offset;
        let end = start + needle.len();
        if !whole_word || is_word_boundary(original, start, end) {
            matches.push(start..end);
            if matches.len() == MAX_FIND_MATCHES {
                break;
            }
            from = end;
        } else {
            from = next_boundary(haystack, start + 1);
        }
    }
    matches
}

/// Case-insensitive fallback for text whose lowercase form has a different byte
/// length (rare: dotted/dotless i, some ligatures).
fn scan_ignore_case(text: &str, query: &str, whole_word: bool) -> Vec<Range<usize>> {
    let needle: Vec<char> = query.chars().flat_map(char::to_lowercase).collect();
    if needle.is_empty() {
        return Vec::new();
    }
    let mut matches = Vec::new();
    for (start, first) in text.char_indices() {
        if !first.to_lowercase().eq(needle[0].to_lowercase()) {
            continue;
        }
        let mut end = start + first.len_utf8();
        let mut matched = true;
        let mut chars = text[end..].char_indices();
        for expected in &needle[1..] {
            match chars.next() {
                Some((offset, actual)) if actual.to_lowercase().eq(expected.to_lowercase()) => {
                    end = start + first.len_utf8() + offset + actual.len_utf8();
                }
                _ => {
                    matched = false;
                    break;
                }
            }
        }
        if matched && (!whole_word || is_word_boundary(text, start, end)) {
            matches.push(start..end);
            if matches.len() == MAX_FIND_MATCHES {
                break;
            }
        }
    }
    matches
}

fn is_word_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

fn is_word_boundary(text: &str, start: usize, end: usize) -> bool {
    let before = text.get(..start).and_then(|head| head.chars().next_back());
    let after = text.get(end..).and_then(|tail| tail.chars().next());
    !before.is_some_and(is_word_char) && !after.is_some_and(is_word_char)
}

fn next_boundary(text: &str, mut offset: usize) -> usize {
    offset = offset.min(text.len());
    while offset < text.len() && !text.is_char_boundary(offset) {
        offset += 1;
    }
    offset
}

/// Background for a match: the selected one is accented, the rest are a plain
/// highlight.
pub fn highlight(current: bool) -> HighlightStyle {
    if current {
        HighlightStyle {
            background_color: Some(color(theme::accent_bg())),
            color: Some(color(theme::accent_border_strong())),
            ..Default::default()
        }
    } else {
        HighlightStyle {
            background_color: Some(color(theme::selected())),
            ..Default::default()
        }
    }
}

fn color(hex: u32) -> Hsla {
    Hsla::from(rgb(hex))
}

/// Clip `highlights` (absolute offsets) to `start..end` and rebase them, which
/// is what splitting a line around the caret needs.
pub fn clip(
    highlights: &[(Range<usize>, HighlightStyle)],
    start: usize,
    end: usize,
) -> Vec<(Range<usize>, HighlightStyle)> {
    highlights
        .iter()
        .filter_map(|(range, style)| {
            let from = range.start.max(start);
            let to = range.end.min(end);
            if from < to {
                Some((from - start..to - start, *style))
            } else {
                None
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ranges(text: &str, query: &str) -> Vec<Range<usize>> {
        find_matches(text, query, true, false, false)
    }

    #[test]
    fn finds_every_occurrence() {
        assert_eq!(ranges("one two one one", "one"), vec![0..3, 8..11, 12..15]);
        assert_eq!(ranges("aaa", "aa"), vec![0..2], "matches do not overlap");
        assert!(ranges("abc", "z").is_empty());
        assert!(ranges("abc", "").is_empty());
    }

    #[test]
    fn case_sensitivity_is_opt_out() {
        let text = "Alpha alpha ALPHA";
        assert_eq!(
            find_matches(text, "alpha", false, false, false),
            vec![0..5, 6..11, 12..17]
        );
        assert_eq!(find_matches(text, "alpha", true, false, false), vec![6..11]);
    }

    #[test]
    fn whole_word_skips_embedded_matches() {
        let text = "cat catalog cat_ cat";
        assert_eq!(
            find_matches(text, "cat", true, true, false),
            vec![0..3, 17..20]
        );
        assert_eq!(
            find_matches(text, "cat", true, false, false),
            vec![0..3, 4..7, 12..15, 17..20]
        );
    }

    #[test]
    fn multibyte_text_and_boundaries() {
        let text = "中文测试 中文";
        assert_eq!(
            find_matches(text, "中文", true, false, false),
            vec![0..6, 13..19]
        );
        // CJK characters count as word characters, so the first hit (followed
        // by 测) is not whole word while the trailing one is.
        assert_eq!(find_matches(text, "中文", true, true, false), vec![13..19]);
    }

    #[test]
    fn regex_and_whole_word_modes() {
        let text = "cat catalog 42 7";
        assert_eq!(
            find_matches(text, r"\d+", true, false, true),
            vec![12..14, 15..16]
        );
        assert_eq!(find_matches(text, r"cat", true, true, true), vec![0..3]);
        assert!(find_matches(text, "(", true, false, true).is_empty());
    }

    #[test]
    fn clipping_rebases_ranges() {
        let style = highlight(false);
        let highlights = vec![(0..4, style), (6..9, style), (20..22, style)];
        assert_eq!(clip(&highlights, 5, 10), vec![(1..4, style)]);
        assert_eq!(clip(&highlights, 0, 10), vec![(0..4, style), (6..9, style)]);
        assert!(clip(&highlights, 10, 20).is_empty());
    }
}
