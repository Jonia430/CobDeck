//! Workspace-scoped content and file-name search backed by `cob-search`.
//!
//! The server searches on the workspace host so the desktop never builds
//! remote `grep`/`find` pipelines. Options map one-to-one onto
//! `cob_search::SearchOptions`; results use workspace-relative `/` paths and
//! byte offsets valid for the text returned by `files.read`.

use std::path::Path;
use std::sync::Mutex;

use cob_fs::{Cancellation, EntryKind};
use cob_search::{SearchError, SearchOptions};
use cob_server_protocol::{
    FileFindHit, FileKind, FileSearchHit, FilesFindParams, FilesFindResult, FilesSearchParams,
    FilesSearchResult, SearchOptionsParams,
};

use crate::error::CoreError;

/// Shared cancellation slot between a transport thread and a running search.
///
/// The flag records that cancellation was requested; while a search runs the
/// slot also holds the callback installed by [`run_cancellable`] that flips
/// the cooperative token handed to the walker. A transport sets the flag and
/// invokes any registered callback from another thread.
pub(crate) type CancelSignal = Mutex<(bool, Option<Box<dyn FnOnce() + Send>>)>;

pub(crate) fn search(
    workspace_id: &str,
    root: &Path,
    params: FilesSearchParams,
    cancel: Option<&CancelSignal>,
) -> Result<FilesSearchResult, CoreError> {
    run_cancellable(cancel, |token| {
        let options = search_options(params.options);
        let response = cob_search::search_cancellable(root, &params.query, &options, token)
            .map_err(search_error)?;
        if token.is_some_and(Cancellation::is_cancelled) {
            return Err(cancelled_error());
        }
        Ok(FilesSearchResult {
            workspace_id: workspace_id.to_string(),
            hits: response
                .hits
                .into_iter()
                .map(|hit| FileSearchHit {
                    path: hit.path,
                    line: hit.line,
                    column: hit.column,
                    preview: hit.preview,
                    match_start: hit.match_start,
                    match_len: hit.match_len,
                    start: hit.start,
                    end: hit.end,
                    context_before: hit.context_before,
                    context_after: hit.context_after,
                })
                .collect(),
            truncated: response.truncated,
            timed_out: response.timed_out,
            files_scanned: response.files_scanned,
            files_skipped: response.files_skipped,
            elapsed_ms: response.elapsed_ms,
        })
    })
}

pub(crate) fn find(
    workspace_id: &str,
    root: &Path,
    params: FilesFindParams,
    cancel: Option<&CancelSignal>,
) -> Result<FilesFindResult, CoreError> {
    run_cancellable(cancel, |token| {
        let requested_limit = if params.options.limit == 0 {
            200
        } else {
            params.options.limit.min(200)
        };
        let options = search_options(params.options);
        let hits = cob_search::find_files_cancellable(root, &params.query, &options, token)
            .map_err(search_error)?;
        if token.is_some_and(Cancellation::is_cancelled) {
            return Err(cancelled_error());
        }
        let truncated = hits.len() >= requested_limit;
        Ok(FilesFindResult {
            workspace_id: workspace_id.to_string(),
            hits: hits
                .into_iter()
                .map(|hit| FileFindHit {
                    path: hit.path,
                    name: hit.name,
                    kind: file_kind(hit.kind),
                    score: hit.score,
                })
                .collect(),
            truncated,
            timed_out: false,
        })
    })
}

/// Run one walk with a cooperative token wired to `cancel`.
///
/// The token only exists while the call is in flight: the callback is
/// cleared before returning, and a cancellation that is already flagged or
/// arrives while the walk runs turns the call into `ErrorCode::Cancelled`.
fn run_cancellable<T>(
    cancel: Option<&CancelSignal>,
    run: impl FnOnce(Option<&Cancellation>) -> Result<T, CoreError>,
) -> Result<T, CoreError> {
    let Some(signal) = cancel else {
        return run(None);
    };
    let token = Cancellation::new();
    {
        let mut state = signal
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.0 {
            return Err(cancelled_error());
        }
        let token = token.clone();
        state.1 = Some(Box::new(move || token.cancel()));
    }
    let result = run(Some(&token));
    let cancelled = {
        let mut state = signal
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let cancelled = state.0;
        if !cancelled {
            state.1 = None;
        }
        cancelled
    };
    if cancelled || token.is_cancelled() {
        return Err(cancelled_error());
    }
    result
}

fn cancelled_error() -> CoreError {
    CoreError::new(
        cob_server_protocol::ErrorCode::Cancelled,
        "search cancelled",
    )
}

fn search_options(options: SearchOptionsParams) -> SearchOptions {
    SearchOptions {
        case_sensitive: options.case_sensitive,
        regex: options.regex,
        whole_word: options.whole_word,
        smart_case: options.smart_case,
        hidden: options.hidden,
        limit: options.limit,
        timeout_ms: options.timeout_ms,
        max_files: options.max_files,
        exclude: options.exclude,
        include: options.include,
        preserve_case: options.preserve_case,
        context_lines: options.context_lines,
        multiline: options.multiline,
        use_gitignore: options.use_gitignore,
    }
}

fn search_error(error: SearchError) -> CoreError {
    match error {
        SearchError::BadRegex(message) => {
            CoreError::invalid_params(format!("invalid regex: {message}"))
        }
        SearchError::BadRoot(message) => {
            CoreError::new(cob_server_protocol::ErrorCode::NotFound, message)
        }
        SearchError::Stale(message) => {
            CoreError::new(cob_server_protocol::ErrorCode::Conflict, message).retryable()
        }
    }
}

fn file_kind(kind: EntryKind) -> FileKind {
    match kind {
        EntryKind::File => FileKind::File,
        EntryKind::Dir => FileKind::Dir,
        EntryKind::Symlink => FileKind::Symlink,
        EntryKind::Other => FileKind::Other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn temp_tree() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(
            root.join("src/main.rs"),
            "fn main() {\n    println!(\"hello\");\n}\n",
        )
        .unwrap();
        std::fs::write(root.join("README.md"), "Hello World\nHELLO again\n").unwrap();
        std::fs::write(root.join(".hidden.txt"), "hello hidden\n").unwrap();
        (dir, root)
    }

    fn search_params(query: &str, options: SearchOptionsParams) -> FilesSearchParams {
        FilesSearchParams {
            workspace_id: "ws-1".into(),
            query: query.into(),
            options,
        }
    }

    #[test]
    fn content_search_maps_hits_and_options() {
        let (_dir, root) = temp_tree();
        let mut options = SearchOptionsParams::default();
        options.case_sensitive = true;
        let result = search("ws-1", &root, search_params("hello", options), None).unwrap();
        assert_eq!(result.workspace_id, "ws-1");
        assert!(!result.truncated);
        let paths: Vec<&str> = result.hits.iter().map(|hit| hit.path.as_str()).collect();
        assert!(paths.contains(&"src/main.rs"));
        assert!(!paths.contains(&"README.md"));
        let hit = result
            .hits
            .iter()
            .find(|hit| hit.path == "src/main.rs")
            .unwrap();
        assert_eq!(hit.line, 2);
        assert_eq!(hit.column, 15);
        assert!(hit.preview.contains("hello"));
        assert!(hit.end > hit.start);

        let mut insensitive = SearchOptionsParams::default();
        insensitive.case_sensitive = false;
        let result = search("ws-1", &root, search_params("hello", insensitive), None).unwrap();
        assert!(result.hits.iter().any(|hit| hit.path == "README.md"));
        assert!(result.hits.iter().all(|hit| hit.path != ".hidden.txt"));

        let mut hidden = SearchOptionsParams::default();
        hidden.hidden = true;
        let result = search("ws-1", &root, search_params("hello", hidden), None).unwrap();
        assert!(result.hits.iter().any(|hit| hit.path == ".hidden.txt"));

        let mut limited = SearchOptionsParams::default();
        limited.limit = 1;
        let result = search("ws-1", &root, search_params("hello", limited), None).unwrap();
        assert_eq!(result.hits.len(), 1);
        assert!(result.truncated);
    }

    #[test]
    fn name_search_ranks_files_and_rejects_bad_regex() {
        let (_dir, root) = temp_tree();
        let result = find(
            "ws-1",
            &root,
            FilesFindParams {
                workspace_id: "ws-1".into(),
                query: "main".into(),
                options: SearchOptionsParams::default(),
            },
            None,
        )
        .unwrap();
        assert!(!result.hits.is_empty());
        assert_eq!(result.hits[0].kind, FileKind::File);
        assert!(result.hits.iter().any(|hit| hit.path == "src/main.rs"));

        let mut options = SearchOptionsParams::default();
        options.regex = true;
        let error = search("ws-1", &root, search_params("(", options), None).unwrap_err();
        assert_eq!(error.code, cob_server_protocol::ErrorCode::InvalidParams);
    }

    #[test]
    fn pre_cancelled_signal_returns_cancelled_for_search_and_find() {
        let (_dir, root) = temp_tree();
        let signal = CancelSignal::new((true, None));

        let error = search(
            "ws-1",
            &root,
            search_params("hello", SearchOptionsParams::default()),
            Some(&signal),
        )
        .unwrap_err();
        assert_eq!(error.code, cob_server_protocol::ErrorCode::Cancelled);

        let error = find(
            "ws-1",
            &root,
            FilesFindParams {
                workspace_id: "ws-1".into(),
                query: "main".into(),
                options: SearchOptionsParams::default(),
            },
            Some(&signal),
        )
        .unwrap_err();
        assert_eq!(error.code, cob_server_protocol::ErrorCode::Cancelled);
    }

    #[test]
    fn live_signal_passes_hits_and_clears_the_callback() {
        let (_dir, root) = temp_tree();
        let signal = CancelSignal::new((false, None));

        let result = search(
            "ws-1",
            &root,
            search_params("hello", SearchOptionsParams::default()),
            Some(&signal),
        )
        .unwrap();
        assert!(result.hits.iter().any(|hit| hit.path == "src/main.rs"));

        let find = find(
            "ws-1",
            &root,
            FilesFindParams {
                workspace_id: "ws-1".into(),
                query: "main".into(),
                options: SearchOptionsParams::default(),
            },
            Some(&signal),
        )
        .unwrap();
        assert!(find.hits.iter().any(|hit| hit.path == "src/main.rs"));

        let state = signal.lock().unwrap();
        assert!(!state.0);
        assert!(state.1.is_none());
    }

    #[test]
    fn cancellation_during_a_walk_overrides_a_successful_result() {
        let signal = CancelSignal::new((false, None));
        let result = run_cancellable(Some(&signal), |token| {
            let token = token.expect("cancellable run receives a token");
            let callback = {
                let mut state = signal.lock().unwrap();
                state.0 = true;
                state.1.take()
            };
            if let Some(callback) = callback {
                callback();
            }
            assert!(token.is_cancelled());
            Ok(())
        });
        assert_eq!(
            result.unwrap_err().code,
            cob_server_protocol::ErrorCode::Cancelled
        );
    }
}
