//! Host-side file and content search, timeouts, query errors and partial results.

use super::files::entry_kind_from_protocol;
use super::{ServerFs, cancellation, map_client_error, pending};
use crate::backend::{FsReply, NameSearchResult, RemoteContentResult};
use crate::search_model::group_remote_hits;
use cob_fs::{Cancellation, FindHit, FsError};
use cob_search::SearchOptions;
use cob_server_client::{Client, ClientError};
use cob_server_protocol::{
    ErrorCode, FileFindHit, FilesFindParams, FilesFindResult, FilesSearchParams, FilesSearchResult,
    METHOD_FILES_FIND, METHOD_FILES_SEARCH, SearchOptionsParams,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use std::time::Duration;

impl ServerFs {
    /// File-name search through the server's `files.find` RPC.
    ///
    /// Covers the same outcome flags as the local backend: a cancelled
    /// search returns an empty result, a client-side RPC timeout returns an
    /// empty result with `timed_out` set, and a server-returned `timed_out` /
    /// `truncated` flag is preserved.
    pub(crate) fn find_names(
        &self,
        query: &str,
        options: SearchOptions,
        timeout: Duration,
        cancel: Option<Cancellation>,
    ) -> FsReply<NameSearchResult> {
        let backend = self.clone();
        let query = query.to_string();
        pending(async move {
            if cancel.as_ref().is_some_and(|token| token.is_cancelled()) {
                return Ok(NameSearchResult::default());
            }
            let mut options = search_options_to_protocol(options);
            // Match the local backend: the desktop deadline is also the
            // server-side search budget in `options.timeout_ms`.
            options.timeout_ms = timeout_millis(timeout);
            let params = FilesFindParams {
                workspace_id: backend.workspace.id.clone(),
                query: query.clone(),
                options,
            };
            let request = search_request::<_, FilesFindResult>(
                &backend.client,
                METHOD_FILES_FIND,
                &params,
                timeout,
                cancel.as_ref(),
            );
            match request.await {
                None => Ok(NameSearchResult::default()),
                Some(Ok(result)) => Ok(name_search_result_from_protocol(result)),
                Some(Err(ClientError::Timeout)) => Ok(NameSearchResult {
                    timed_out: true,
                    ..NameSearchResult::default()
                }),
                Some(Err(error)) => Err(map_search_client_error(error, &query)),
            }
        })
    }

    /// Content search through the server's `files.search` RPC.
    ///
    /// Preserve first-seen file order and exact occurrence ranges.
    pub(crate) fn search_content(
        &self,
        query: &str,
        options: SearchOptions,
        timeout: Duration,
        cancel: Option<Cancellation>,
    ) -> FsReply<RemoteContentResult> {
        let backend = self.clone();
        let query = query.to_string();
        pending(async move {
            if cancel.as_ref().is_some_and(|token| token.is_cancelled()) {
                return Ok(RemoteContentResult::default());
            }
            let mut options = search_options_to_protocol(options);
            // Match the local backend: the desktop deadline is also the
            // server-side search budget in `options.timeout_ms`.
            options.timeout_ms = timeout_millis(timeout);
            let params = FilesSearchParams {
                workspace_id: backend.workspace.id.clone(),
                query: query.clone(),
                options,
            };
            let request = search_request::<_, FilesSearchResult>(
                &backend.client,
                METHOD_FILES_SEARCH,
                &params,
                timeout,
                cancel.as_ref(),
            );
            match request.await {
                None => Ok(RemoteContentResult::default()),
                Some(Ok(result)) => Ok(remote_content_result_from_protocol(result)),
                Some(Err(ClientError::Timeout)) => Ok(RemoteContentResult {
                    timed_out: true,
                    ..RemoteContentResult::default()
                }),
                Some(Err(error)) => Err(map_search_client_error(error, &query)),
            }
        })
    }
}

/// Allow time for the final response over SSH after the host hits its scan
/// budget. The host can then return useful partial results with timed_out.
async fn search_request<P: Serialize, R: DeserializeOwned>(
    client: &Client,
    method: &str,
    params: &P,
    timeout: Duration,
    cancel: Option<&Cancellation>,
) -> Option<Result<R, ClientError>> {
    let params = match serde_json::to_value(params) {
        Ok(params) => params,
        Err(error) => {
            return Some(Err(ClientError::Malformed(format!(
                "invalid {method} params: {error}"
            ))));
        }
    };
    let deadline = timeout.saturating_add((timeout / 5).min(Duration::from_secs(2)));
    let value = match client
        .request_cancellable(method, params, deadline, cancellation(cancel))
        .await
    {
        Ok(value) => value?,
        Err(error) => return Some(Err(error)),
    };
    Some(
        serde_json::from_value(value)
            .map_err(|error| ClientError::Malformed(format!("invalid {method} result: {error}"))),
    )
}

fn timeout_millis(timeout: Duration) -> u64 {
    u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX)
}

fn search_options_to_protocol(options: SearchOptions) -> SearchOptionsParams {
    SearchOptionsParams {
        fuzzy: options.fuzzy,
        refresh_index: options.refresh_index,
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

fn name_search_result_from_protocol(result: FilesFindResult) -> NameSearchResult {
    NameSearchResult {
        hits: result
            .hits
            .into_iter()
            .map(|hit: FileFindHit| FindHit {
                path: hit.path,
                name: hit.name,
                kind: entry_kind_from_protocol(hit.kind),
                score: hit.score,
            })
            .collect(),
        truncated: result.truncated,
        timed_out: result.timed_out,
    }
}

fn remote_content_result_from_protocol(result: FilesSearchResult) -> RemoteContentResult {
    RemoteContentResult {
        files: group_remote_hits(result.hits),
        truncated: result.truncated,
        timed_out: result.timed_out,
    }
}

/// Search invalid-parameter errors carry the query error text (for example
/// `invalid regex: ...`); keep it intact instead of rewriting it into a bad
/// path.
fn map_search_client_error(error: ClientError, query: &str) -> FsError {
    match error {
        ClientError::Protocol(error) if error.code == ErrorCode::InvalidParams => {
            FsError::Io(error.message)
        }
        other => map_client_error(other, query),
    }
}
