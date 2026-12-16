//! SEARCH-panel model for the 1.0 shell.
//!
//! `cob-search` already walks the local tree and parses the remote `grep`
//! output; this module only turns both result shapes into the grouped rows the
//! panel paints. Grouping happens once when a result lands and is stored in
//! the workspace's search state, so the per-frame path never regroups hits.

use crate::i18n::tr;
use cob_search::SearchHit;
use cob_search::plan::RemoteContentHit;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct SearchQueryOptions {
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub regex: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SearchToggle {
    CaseSensitive,
    WholeWord,
    Regex,
}

impl SearchQueryOptions {
    pub(crate) fn toggle(&mut self, option: SearchToggle) {
        match option {
            SearchToggle::CaseSensitive => self.case_sensitive = !self.case_sensitive,
            SearchToggle::WholeWord => self.whole_word = !self.whole_word,
            SearchToggle::Regex => self.regex = !self.regex,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum SearchMode {
    /// File-name matching (`find` / the local walker).
    #[default]
    Names,
    /// Content matching (`cob-search` / remote `grep`).
    Content,
}

impl SearchMode {
    pub(crate) fn label(self) -> String {
        match self {
            Self::Names => tr("文件名"),
            Self::Content => tr("内容"),
        }
    }
}

/// One matching line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ContentHitRow {
    pub line: usize,
    pub preview: String,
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

/// Group local walker hits by file, keeping first-seen file order.
pub(crate) fn group_search_hits(hits: &[SearchHit]) -> Vec<ContentFileRow> {
    let mut grouped: Vec<ContentFileRow> = Vec::new();
    for hit in hits {
        let row = ContentHitRow {
            line: hit.line,
            preview: hit.preview.clone(),
        };
        match grouped.iter_mut().find(|group| group.path == hit.path) {
            Some(group) => group.hits.push(row),
            None => grouped.push(ContentFileRow {
                path: hit.path.clone(),
                hits: vec![row],
            }),
        }
    }
    grouped
}

/// Group remote `grep` hits by file. The parser already emits a hit per line,
/// in output order, so the same first-seen rule applies.
pub(crate) fn group_remote_hits(hits: &[RemoteContentHit]) -> Vec<ContentFileRow> {
    let mut grouped: Vec<ContentFileRow> = Vec::new();
    for hit in hits {
        let row = ContentHitRow {
            line: hit.line,
            preview: hit.preview.clone(),
        };
        match grouped.iter_mut().find(|group| group.path == hit.path) {
            Some(group) => group.hits.push(row),
            None => grouped.push(ContentFileRow {
                path: hit.path.clone(),
                hits: vec![row],
            }),
        }
    }
    grouped
}

/// Total matching lines across every file.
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
        let files = group_search_hits(&hits);
        assert_eq!(files.len(), 2);
        assert_eq!(files[0].path, "src/b.rs");
        assert_eq!(files[0].hits.len(), 2);
        assert_eq!(files[1].path, "src/a.rs");
        assert_eq!(hit_count(&files), 3);
    }

    #[test]
    fn remote_hits_group_the_same_way() {
        let hits = [
            RemoteContentHit {
                path: "notes/a.txt".into(),
                line: 1,
                preview: "alpha".into(),
                context_before: Vec::new(),
                context_after: Vec::new(),
            },
            RemoteContentHit {
                path: "notes/a.txt".into(),
                line: 4,
                preview: "alpha again".into(),
                context_before: Vec::new(),
                context_after: Vec::new(),
            },
        ];
        let files = group_remote_hits(&hits);
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].name(), "a.txt");
        assert_eq!(files[0].folder(), "notes");
        assert_eq!(files[0].hits[1].line, 4);
    }

    #[test]
    fn search_box_toggles_flip_independently() {
        let mut options = SearchQueryOptions::default();
        options.toggle(SearchToggle::CaseSensitive);
        options.toggle(SearchToggle::WholeWord);
        assert_eq!(
            options,
            SearchQueryOptions {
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
                case_sensitive: true,
                whole_word: false,
                regex: true,
            }
        );
    }
}
