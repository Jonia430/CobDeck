use super::*;
use crate::{find_files_cancellable, search};

fn write(dir: &Path, name: &str, contents: impl AsRef<[u8]>) {
    let path = dir.join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, contents).unwrap();
}

fn options() -> SearchOptions {
    SearchOptions {
        timeout_ms: 10_000,
        ..SearchOptions::default()
    }
}

#[test]
fn name_and_content_search_share_paths_but_only_content_reads_files() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "src/ab.rs", "apple");
    write(dir.path(), "src/alpha_beta.rs", "pear");
    write(dir.path(), "src/AlphaBeta.java", "mango");
    let index = SearchIndex::new(dir.path());
    let mut opts = SearchOptions {
        fuzzy: true,
        limit: 2,
        ..options()
    };
    let names = index.find("ab", &opts, None).unwrap();
    assert_eq!(names.hits.len(), 2);
    assert!(names.truncated);
    assert_eq!(names.hits[0].name, "ab.rs");
    opts.fuzzy = false;
    opts.limit = 1;
    let names = index.find("ab.rs", &opts, None).unwrap();
    assert!(!names.truncated, "exactly at limit is complete");
    assert_eq!(index.memory.reads.load(Relaxed), 0);
    for query in ["apple", "fruit", "pe", "mango"] {
        let response = index.search(query, &opts, None).unwrap();
        assert_eq!(response.hits.len(), usize::from(query != "fruit"));
    }
    assert_eq!(index.memory.walks.load(Relaxed), 1);
    assert_eq!(index.memory.reads.load(Relaxed), 3);
}

#[test]
fn invalidation_reuses_clean_documents_and_drops_deleted_subtrees() {
    let dir = tempfile::tempdir().unwrap();
    let index = SearchIndex::new(dir.path());
    let opts = options();
    write(dir.path(), "src/a", "first");
    write(dir.path(), "b", "unchanged");
    let count = |q| index.search(q, &opts, None).unwrap().hits.len();
    assert_eq!(count("first"), 1);
    write(dir.path(), "src/a", "third");
    index.invalidate(&["src/a".into()], false, false);
    assert_eq!(count("first"), 0);
    assert_eq!(count("third"), 1);
    assert_eq!(index.memory.walks.load(Relaxed), 1);
    assert_eq!(index.memory.reads.load(Relaxed), 3);

    fs::rename(dir.path().join("src"), dir.path().join("test")).unwrap();
    write(dir.path(), "new", "third");
    index.invalidate(&["src".into(), "test".into(), "new".into()], true, false);
    assert_eq!(count("third"), 2);
    assert_eq!(index.memory.reads.load(Relaxed), 5);
    fs::remove_file(dir.path().join("new")).unwrap();
    index.invalidate(&["new".into()], true, false);
    assert_eq!(count("third"), 1);
    assert_eq!(index.memory.reads.load(Relaxed), 5);
    index.invalidate(
        &["target/build/out".into(), ".git/index".into()],
        true,
        false,
    );
    assert_eq!(count("third"), 1);
    assert_eq!(index.memory.walks.load(Relaxed), 3);
    write(dir.path(), ".gitignore", "test/\n");
    index.invalidate(&[".gitignore".into()], false, false);
    assert_eq!(count("third"), 0);
    write(dir.path(), "b", "third");
    index.invalidate(&[], false, true);
    assert_eq!(count("third"), 1);
    write(dir.path(), "b", "fourth");
    let refresh = SearchOptions {
        refresh_index: true,
        ..opts
    };
    assert_eq!(
        index.search("fourth", &refresh, None).unwrap().hits.len(),
        1
    );
}

#[test]
fn filters_are_scoped_and_never_bypass_limits_or_cancellation() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    for path in [
        ".hidden",
        "src/a.rs",
        "src/b.js",
        ".git/ignored",
        "target/output",
    ] {
        write(root, path, "needle needle");
    }
    let index = SearchIndex::new(root);
    let mut opts = options();
    assert_eq!(index.search("needle", &opts, None).unwrap().hits.len(), 4);
    opts.hidden = true;
    assert_eq!(index.search("needle", &opts, None).unwrap().hits.len(), 6);
    opts.include = vec!["*.rs".into()];
    assert_eq!(index.search("needle", &opts, None).unwrap().hits.len(), 2);
    opts.include.clear();
    opts.exclude = vec!["*.rs".into()];
    assert_eq!(index.search("needle", &opts, None).unwrap().hits.len(), 4);
    opts.max_files = 1;
    let limited = index.search("nowhere", &opts, None).unwrap();
    assert!(limited.truncated);
    assert_eq!(limited.files_scanned, 1);
    let token = Cancellation::new();
    token.cancel();
    assert!(
        index
            .find("a", &opts, Some(&token))
            .unwrap()
            .hits
            .is_empty()
    );
    assert_eq!(
        index
            .search("needle", &opts, Some(&token))
            .unwrap()
            .files_scanned,
        0
    );
    assert!(
        index
            .find(
                "[",
                &SearchOptions {
                    regex: true,
                    ..opts
                },
                None
            )
            .is_err()
    );
}

#[test]
fn verified_hits_match_fresh_walk_for_regex_folds_unicode_and_utf16() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let text = "Σσς Straße\r\nKeyſtone 中文 😀\r\nfn Target() {\r\n   démo();\r\n}\r\n";
    write(root, "a", text);
    write(
        root,
        "b",
        cob_fs::encode_text(text, cob_fs::TextEncoding::Utf16Le, cob_fs::LineEnding::Lf),
    );
    write(root, "binary", b"\0\0\0target");
    write(root, "c", "another line\n");
    let index = SearchIndex::new(root);
    index.search("warm", &options(), None).unwrap();
    let canonical = |response: SearchResponse| {
        let mut result = response
            .hits
            .into_iter()
            .map(|h| {
                (
                    h.path,
                    h.line,
                    h.column,
                    h.preview,
                    h.match_start,
                    h.match_len,
                    h.start,
                    h.end,
                    h.context_before,
                    h.context_after,
                )
            })
            .collect::<Vec<_>>();
        result.sort();
        result
    };
    for query in [
        "keystone",
        "ΣΣΣ",
        "中文",
        "😀",
        "target",
        "Target",
        "démo",
        "fn",
        "a",
        "abc|中文",
        r"^fn\s+\w+",
        "fn.*démo",
        ".*",
        "(?i:target)",
        r"\w{1,4}",
    ] {
        for (regex, case_sensitive, whole_word, multiline) in [
            (false, false, false, false),
            (false, true, true, false),
            (true, false, false, false),
            (true, true, false, true),
        ] {
            let opts = SearchOptions {
                regex,
                case_sensitive,
                whole_word,
                multiline,
                context_lines: 1,
                limit: 500,
                ..options()
            };
            assert_eq!(
                canonical(index.search(query, &opts, None).unwrap()),
                canonical(search(root, query, &opts).unwrap()),
                "query {query}, {opts:?}"
            );
        }
    }
    let opts = SearchOptions {
        multiline: true,
        ..options()
    };
    assert_eq!(index.search("中文", &opts, None).unwrap().hits.len(), 2);
}

#[test]
fn signature_rejects_absent_literals_without_a_text_cache() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "file", "a short phrase");
    let index = SearchIndex::new(dir.path());
    index.memory.text.store(MAX_TEXT_BYTES, Relaxed);
    let opts = options();
    index.search("warm", &opts, None).unwrap();
    assert!(
        index
            .search("missing", &opts, None)
            .unwrap()
            .hits
            .is_empty()
    );
    assert_eq!(index.memory.reads.load(Relaxed), 1);
    assert_eq!(index.search("phrase", &opts, None).unwrap().hits.len(), 1);
    assert_eq!(index.memory.reads.load(Relaxed), 2);
    index.memory.signatures.store(MAX_SIGNATURE_BYTES, Relaxed);
    write(dir.path(), "file2", "another phrase");
    index.invalidate(&["file2".into()], true, false);
    for _ in 0..2 {
        assert_eq!(index.search("phrase", &opts, None).unwrap().hits.len(), 2);
    }
}

#[test]
fn long_unicode_match_has_bounded_preview_and_full_offsets() {
    let dir = tempfile::tempdir().unwrap();
    let text = "界".repeat(10_000);
    write(dir.path(), "file", &text);
    let index = SearchIndex::new(dir.path());
    let opts = SearchOptions {
        regex: true,
        ..options()
    };
    let response = index.search(".+", &opts, None).unwrap();
    let hit = &response.hits[0];
    assert_eq!(hit.preview.chars().count(), crate::PREVIEW_CHARS);
    assert_eq!(hit.match_len, crate::PREVIEW_CHARS);
    assert_eq!(hit.end, text.len());
}

#[test]
fn fuzzy_highlights_and_path_regexes_use_the_ranked_match() {
    let opts = SearchOptions {
        fuzzy: true,
        ..options()
    };
    let highlight = |q: &str, path: &str, options: &SearchOptions| {
        let matcher = crate::NameMatcher::new(q, options).unwrap();
        assert!(matcher.score(path).is_some());
        matcher
            .highlights(path)
            .into_iter()
            .map(|r| &path[r])
            .collect::<String>()
    };
    assert_eq!(highlight("smdl", "src/SearchModel.ts", &opts), "SMdl");
    assert_eq!(highlight("s测例", "src/测试用例.rs", &opts), "s测例");
    assert_eq!(highlight("m", "src/ModuleModel.rs", &opts), "MM");
    let opts = SearchOptions {
        regex: true,
        ..opts
    };
    assert_eq!(highlight("^模块", "项目/模块.rs", &opts), "模块");
    assert_eq!(
        highlight(r"^项目/.*\.rs$", "项目/模块.rs", &opts),
        "项目/模块.rs"
    );
    let anchored = crate::NameMatcher::new("^smdl", &opts).unwrap();
    assert!(anchored.score("src/SearchModel.ts").is_none());
}

#[test]
fn content_search_keeps_literal_spaces_for_precise_matches() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "a", "foobar foo barfood\n");
    let index = SearchIndex::new(dir.path());
    let hits = index.search(" foo ", &options(), None).unwrap().hits;
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].start..hits[0].end, 6..11);
    assert!(
        index
            .search("   ", &options(), None)
            .unwrap()
            .hits
            .is_empty()
    );
    assert_eq!(
        crate::replace_all(dir.path(), " foo ", " ", &options())
            .unwrap()
            .replacements,
        1
    );
    assert_eq!(
        fs::read_to_string(dir.path().join("a")).unwrap(),
        "foobar barfood\n"
    );
}

#[test]
fn stopping_early_drops_readers_and_reuses_the_partial_index() {
    let dir = tempfile::tempdir().unwrap();
    for n in 0..300 {
        write(
            dir.path(),
            &format!("{n:03}.rs"),
            format!("fn item_{n}() {{}}\n"),
        );
    }
    let index = SearchIndex::new(dir.path());
    let token = Cancellation::new();
    let root = dir.path().canonicalize().unwrap();
    let mut seen = 0;
    visit_content(
        &root,
        &options(),
        Some(&index),
        &Filter::default(),
        || token.is_cancelled(),
        |_, source| {
            assert!(matches!(source, Source::Text(_)));
            seen += 1;
            token.cancel();
            true
        },
    );
    assert_eq!(seen, 1);
    assert!(index.memory.reads.load(Relaxed) < 16);
    let opts = SearchOptions {
        limit: 2,
        ..options()
    };
    let few = index.search("item", &opts, None).unwrap();
    assert!(few.truncated);
    assert_eq!(few.hits.len(), 2);
    let last = index.search("item_299", &opts, None).unwrap();
    assert_eq!(last.hits[0].path, "299.rs");
    assert_eq!(index.memory.reads.load(Relaxed), 300);
}

#[test]
fn oversized_scope_streams_until_refresh_without_retrying_a_partial_catalog() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "file.rs", "needle");
    let index = SearchIndex::new(dir.path());
    let mut opts = options();
    index.find("file", &opts, None).unwrap();
    {
        let mut state = index.state.lock().unwrap();
        let catalog = Arc::get_mut(state.snapshot.as_mut().unwrap()).unwrap();
        catalog.files.clear();
        catalog.oversized = true;
    }
    assert_eq!(index.find("file", &opts, None).unwrap().hits.len(), 1);
    assert_eq!(index.search("needle", &opts, None).unwrap().hits.len(), 1);
    assert_eq!(index.memory.walks.load(Relaxed), 1);
    opts.refresh_index = true;
    assert_eq!(index.search("needle", &opts, None).unwrap().hits.len(), 1);
    assert_eq!(index.memory.walks.load(Relaxed), 2);
}

#[cfg(unix)]
#[test]
fn unix_paths_cannot_be_reinterpreted_as_workspace_separators() {
    let root = Path::new("/workspace");
    assert_eq!(relative_path(root, &root.join(r"..\outside")), None);
    assert_eq!(relative_path(root, Path::new("/outside")), None);
}

/// Run explicitly with cargo test -p cob-search profile_workspace -- --ignored --nocapture.
/// Wall times are diagnostic only. I/O counts and the last-file hit are assertions.
#[test]
#[ignore = "creates 6000 files for a cold/warm comparison"]
fn profile_workspace() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let body = "fn read_value() { let text = \"regular content 你好\"; }\n".repeat(32);
    for n in 0..6000 {
        write(
            root,
            &format!("src/{:02}/module_{n:04}.rs", n / 100),
            format!("{body}end_{n:04}"),
        );
    }
    let index = SearchIndex::new(root);
    let opts = SearchOptions {
        max_files: 100_000,
        timeout_ms: 60_000,
        ..options()
    };
    let start = Instant::now();
    assert_eq!(
        find_files_cancellable(root, "module_5999", &opts, None)
            .unwrap()
            .len(),
        1
    );
    let walk_names = start.elapsed();
    let start = Instant::now();
    assert_eq!(
        index.find("module_5999", &opts, None).unwrap().hits.len(),
        1
    );
    let cold_names = start.elapsed();
    let start = Instant::now();
    for n in 0..20 {
        assert_eq!(
            index
                .find(&format!("module_{n:04}"), &opts, None)
                .unwrap()
                .hits
                .len(),
            1
        );
    }
    let warm_names = start.elapsed() / 20;
    let start = Instant::now();
    assert_eq!(search(root, "end_5999", &opts).unwrap().hits.len(), 1);
    let walk_content = start.elapsed();
    let start = Instant::now();
    assert_eq!(index.search("end_5999", &opts, None).unwrap().hits.len(), 1);
    let cold_content = start.elapsed();
    let start = Instant::now();
    for n in 0..20 {
        assert_eq!(
            index
                .search(&format!("end_{n:04}"), &opts, None)
                .unwrap()
                .hits
                .len(),
            1
        );
    }
    let warm_content = start.elapsed() / 20;
    println!(
        "6000 files, names: walk {walk_names:?}, cold {cold_names:?}, warm {warm_names:?}; content: walk {walk_content:?}, cold {cold_content:?}, warm {warm_content:?}; signatures {} bytes, text {} bytes",
        index.memory.signatures.load(Relaxed),
        index.memory.text.load(Relaxed)
    );
    assert_eq!(index.memory.walks.load(Relaxed), 1);
    assert_eq!(index.memory.reads.load(Relaxed), 6000);
}
