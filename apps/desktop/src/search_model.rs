//! Local and SSH search results share the same presentation. Preview positions
//! count characters, while the editor selection uses normalized UTF-8 byte offsets.

use std::collections::HashMap;
use std::ops::Range;

use crate::i18n::tr;
use cob_search::SearchHit;
use cob_server_protocol::FileSearchHit;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SearchQueryOptions {
    pub fuzzy: bool,
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub regex: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SearchToggle {
    Fuzzy,
    CaseSensitive,
    WholeWord,
    Regex,
}

impl Default for SearchQueryOptions {
    fn default() -> Self {
        Self {
            fuzzy: true,
            case_sensitive: false,
            whole_word: false,
            regex: false,
        }
    }
}

impl SearchQueryOptions {
    pub(crate) fn fuzzy_enabled(self) -> bool {
        self.fuzzy && !self.whole_word && !self.regex
    }

    pub(crate) fn toggle(&mut self, option: SearchToggle) {
        match option {
            SearchToggle::Fuzzy => self.fuzzy = !self.fuzzy,
            SearchToggle::CaseSensitive => self.case_sensitive = !self.case_sensitive,
            SearchToggle::WholeWord => self.whole_word = !self.whole_word,
            SearchToggle::Regex => self.regex = !self.regex,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum SearchMode {
    #[default]
    Names,
    Content,
}

impl SearchMode {
    pub(crate) fn query(self, input: &str) -> &str {
        if self == Self::Names || input.trim().is_empty() {
            input.trim()
        } else {
            input
        }
    }

    pub(crate) fn label(self) -> String {
        match self {
            Self::Names => tr("文件名"),
            Self::Content => tr("内容"),
        }
    }
}

/// Separate occurrences on the same line keep distinct editor ranges.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ContentHitRow {
    pub line: usize,
    pub preview: String,
    pub highlight: Range<usize>,
    pub range: Range<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SearchLocation {
    pub line: usize,
    pub range: Range<usize>,
    pub matched: String,
}

impl ContentHitRow {
    fn new(line: usize, preview: String, start: usize, len: usize, range: Range<usize>) -> Self {
        let offset = |n| {
            preview
                .char_indices()
                .nth(n)
                .map_or(preview.len(), |(i, _)| i)
        };
        let highlight = offset(start)..offset(start.saturating_add(len));
        Self {
            line,
            preview,
            highlight,
            range,
        }
    }

    pub fn location(&self) -> SearchLocation {
        SearchLocation {
            line: self.line,
            range: self.range.clone(),
            matched: self.preview[self.highlight.clone()].to_owned(),
        }
    }

    /// Keep the match near the left edge even in narrow docks and long lines.
    pub fn excerpt(&self, panel_width: f32) -> (String, Range<usize>) {
        let prefix = self.preview[..self.highlight.start].trim_start();
        // Budget the gutter and a few matching characters first. A wide
        // character consumes roughly two Latin cells in the result font.
        let units = |c: char| if c.is_ascii() { 1 } else { 2 };
        let width = ((panel_width - 76.) / 7.).max(10.) as usize;
        let visible_match = self.preview[self.highlight.clone()]
            .chars()
            .take(12)
            .map(units)
            .sum::<usize>();
        let mut budget = width.saturating_sub(visible_match.min(width / 2));
        let mut skip = prefix.len();
        for (i, c) in prefix.char_indices().rev() {
            if units(c) > budget {
                break;
            }
            skip = i;
            budget -= units(c);
        }
        let mut text = if skip > 0 {
            String::from("…")
        } else {
            String::new()
        };
        text.push_str(&prefix[skip..]);
        let offset = text.len();
        text.push_str(&self.preview[self.highlight.start..]);
        (text, offset..offset + self.highlight.len())
    }
}

/// All matches in one file, in file order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ContentFileRow {
    pub path: String,
    pub hits: Vec<ContentHitRow>,
}

impl ContentFileRow {
    pub(crate) fn name(&self) -> &str {
        self.path.rsplit('/').next().unwrap_or(&self.path)
    }

    pub(crate) fn folder(&self) -> &str {
        match self.path.rsplit_once('/') {
            Some((folder, _)) => folder,
            None => "",
        }
    }
}

fn group_hits(hits: impl Iterator<Item = (String, ContentHitRow)>) -> Vec<ContentFileRow> {
    let mut grouped = Vec::new();
    let mut positions = HashMap::new();
    for (path, row) in hits {
        let index = *positions.entry(path.clone()).or_insert_with(|| {
            grouped.push(ContentFileRow {
                path,
                hits: Vec::new(),
            });
            grouped.len() - 1
        });
        grouped[index].hits.push(row);
    }
    grouped
}

pub(crate) fn group_search_hits(hits: Vec<SearchHit>) -> Vec<ContentFileRow> {
    group_hits(hits.into_iter().map(|hit| {
        (
            hit.path,
            ContentHitRow::new(
                hit.line,
                hit.preview,
                hit.match_start,
                hit.match_len,
                hit.start..hit.end,
            ),
        )
    }))
}

pub(crate) fn group_remote_hits(hits: Vec<FileSearchHit>) -> Vec<ContentFileRow> {
    group_hits(hits.into_iter().map(|hit| {
        (
            hit.path,
            ContentHitRow::new(
                hit.line,
                hit.preview,
                hit.match_start,
                hit.match_len,
                hit.start..hit.end,
            ),
        )
    }))
}

/// Total matching occurrences across every file.
pub(crate) fn hit_count(files: &[ContentFileRow]) -> usize {
    files.iter().map(|file| file.hits.len()).sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn local_hit(path: &str, line: usize) -> SearchHit {
        SearchHit {
            path: path.to_string(),
            line,
            column: 0,
            preview: format!("line {line}"),
            match_start: 0,
            match_len: 0,
            start: 0,
            end: 0,
            context_before: Vec::new(),
            context_after: Vec::new(),
        }
    }

    #[test]
    fn local_hits_group_by_file_in_first_seen_order() {
        let hits = [
            local_hit("src/b.rs", 3),
            local_hit("src/a.rs", 1),
            local_hit("src/b.rs", 9),
        ];
        let files = group_search_hits(hits.into());
        assert_eq!(files.len(), 2);
        assert_eq!(files[0].path, "src/b.rs");
        assert_eq!(files[0].hits.len(), 2);
        assert_eq!(files[1].path, "src/a.rs");
        assert_eq!(hit_count(&files), 3);
    }

    #[test]
    fn remote_hits_group_the_same_way() {
        let hits = [
            FileSearchHit {
                column: 1,
                start: 0,
                end: 5,
                match_start: 0,
                match_len: 5,
                path: "notes/a.txt".into(),
                line: 1,
                preview: "alpha".into(),
                context_before: Vec::new(),
                context_after: Vec::new(),
            },
            FileSearchHit {
                column: 1,
                start: 0,
                end: 5,
                match_start: 0,
                match_len: 5,
                path: "notes/a.txt".into(),
                line: 4,
                preview: "alpha again".into(),
                context_before: Vec::new(),
                context_after: Vec::new(),
            },
        ];
        let files = group_remote_hits(hits.into());
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].name(), "a.txt");
        assert_eq!(files[0].folder(), "notes");
        assert_eq!(files[0].hits[1].line, 4);
    }

    #[test]
    fn unicode_excerpt_and_editor_range_use_their_own_offsets() {
        let preview = "    ABCDEFGHIJKLMNOPQR 😀你好 world";
        let start = preview.chars().position(|c| c == '你').unwrap();
        let hit = ContentHitRow::new(3, preview.into(), start, 2, 87..93);
        let (text, highlight) = hit.excerpt(220.);
        assert!(text.starts_with('…'));
        let (wide, selection) = hit.excerpt(400.);
        assert_eq!(wide, preview.trim_start());
        assert_eq!(&wide[selection], "你好");
        assert_eq!(&text[highlight], "你好");
        assert_eq!(hit.location().matched, "你好");
        assert_eq!(hit.location().range, 87..93);
    }

    #[test]
    fn file_search_trims_input_but_content_preserves_literal_spaces() {
        assert_eq!(SearchMode::Names.query(" foo "), "foo");
        assert_eq!(SearchMode::Content.query(" foo "), " foo ");
        assert_eq!(SearchMode::Content.query("  "), "");
    }

    #[test]
    fn search_box_toggles_flip_independently() {
        let mut options = SearchQueryOptions::default();
        options.toggle(SearchToggle::CaseSensitive);
        options.toggle(SearchToggle::WholeWord);
        assert_eq!(
            options,
            SearchQueryOptions {
                fuzzy: true,
                case_sensitive: true,
                whole_word: true,
                regex: false,
            }
        );
        options.toggle(SearchToggle::WholeWord);
        options.toggle(SearchToggle::Regex);
        assert_eq!(
            options,
            SearchQueryOptions {
                fuzzy: true,
                case_sensitive: true,
                whole_word: false,
                regex: true,
            }
        );
    }
}
