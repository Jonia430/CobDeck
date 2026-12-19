//! Conversions from server Git protocol results to the `cob_git` models the
//! desktop UI already renders.
//!
//! These are pure data mappings: no GPUI, terminal, or transport state is
//! involved. Diff text stays on the existing patch rendering path; this
//! module does not build diff documents.

use std::path::PathBuf;

use cob_git::{CommitDetail, GitBranch, GitCommit, GitFile, GitOperation, GitStatus};
use cob_server_protocol::{GitBranchesResult, GitLogResult, GitShowResult, GitStatusResult};

/// Map one protocol status result onto the `cob_git` status model.
///
/// An unknown operation string falls back to [`GitOperation::None`]; the
/// server only emits the four documented labels, so any other value is
/// treated as "no operation in progress" rather than mislabelled.
pub(crate) fn status_from_protocol(result: GitStatusResult) -> GitStatus {
    let operation = match result.operation.as_str() {
        "" => GitOperation::None,
        "merge" => GitOperation::Merge,
        "rebase" => GitOperation::Rebase,
        "cherry-pick" => GitOperation::CherryPick,
        "revert" => GitOperation::Revert,
        _ => GitOperation::None,
    };
    let files = result
        .files
        .into_iter()
        .map(|entry| GitFile {
            path: entry.path,
            orig_path: entry.orig_path,
            index: entry.index,
            worktree: entry.worktree,
            staged: entry.staged,
            unstaged: entry.unstaged,
            kind: entry.kind,
            label: entry.label,
        })
        .collect();
    GitStatus {
        is_repo: result.is_repo,
        root: PathBuf::from(result.root),
        branch: result.branch,
        upstream: result.upstream,
        ahead: result.ahead,
        behind: result.behind,
        operation,
        files,
        ignored: result.ignored,
        error: result.error,
    }
}

/// Map a protocol log result onto the `cob_git` commit list, preserving the
/// server's order.
pub(crate) fn commits_from_protocol(result: GitLogResult) -> Vec<GitCommit> {
    result
        .commits
        .into_iter()
        .map(|entry| GitCommit {
            hash: entry.hash,
            author: entry.author,
            date: entry.date,
            subject: entry.subject,
        })
        .collect()
}

/// Map a protocol show result onto [`CommitDetail`].
///
/// [`CommitDetail`] has no truncation field: callers must inspect
/// `GitShowResult::truncated` before calling (for example, to decide whether
/// to show a truncation notice) because the patch here is passed through
/// as-is.
pub(crate) fn commit_detail_from_protocol(result: GitShowResult) -> CommitDetail {
    CommitDetail {
        hash: result.hash,
        author: result.author,
        date: result.date,
        message: result.message,
        patch: result.patch,
    }
}

/// Map a protocol branch list onto the `cob_git` branch list, preserving the
/// server's order.
pub(crate) fn branches_from_protocol(result: GitBranchesResult) -> Vec<GitBranch> {
    result
        .branches
        .into_iter()
        .map(|entry| GitBranch {
            name: entry.name,
            current: entry.current,
            upstream: entry.upstream,
            ahead: entry.ahead,
            behind: entry.behind,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use cob_server_protocol::{GitBranchEntry, GitCommitEntry, GitFileEntry};

    fn status_result() -> GitStatusResult {
        GitStatusResult {
            workspace_id: "ws-1".to_string(),
            generation: 7,
            is_repo: true,
            root: "C:\\repo".to_string(),
            branch: "main".to_string(),
            upstream: Some("origin/main".to_string()),
            ahead: 3,
            behind: 2,
            operation: "merge".to_string(),
            files: vec![
                GitFileEntry {
                    path: "src/a.rs".to_string(),
                    orig_path: None,
                    index: 'M',
                    worktree: ' ',
                    staged: true,
                    unstaged: false,
                    kind: "modified".to_string(),
                    label: "M".to_string(),
                },
                GitFileEntry {
                    path: "src/new.rs".to_string(),
                    orig_path: Some("src/old.rs".to_string()),
                    index: 'R',
                    worktree: '?',
                    staged: false,
                    unstaged: true,
                    kind: "renamed".to_string(),
                    label: "R".to_string(),
                },
            ],
            ignored: vec!["target/".to_string(), "*.log".to_string()],
            error: Some("warning text".to_string()),
        }
    }

    #[test]
    fn status_maps_every_field() {
        let status = status_from_protocol(status_result());
        assert!(status.is_repo);
        assert_eq!(status.root, PathBuf::from("C:\\repo"));
        assert_eq!(status.branch, "main");
        assert_eq!(status.upstream.as_deref(), Some("origin/main"));
        assert_eq!(status.ahead, 3);
        assert_eq!(status.behind, 2);
        assert_eq!(status.operation, GitOperation::Merge);
        assert_eq!(status.ignored, vec!["target/", "*.log"]);
        assert_eq!(status.error.as_deref(), Some("warning text"));
        assert_eq!(status.files.len(), 2);
        assert_eq!(
            status.files[0],
            GitFile {
                path: "src/a.rs".to_string(),
                orig_path: None,
                index: 'M',
                worktree: ' ',
                staged: true,
                unstaged: false,
                kind: "modified".to_string(),
                label: "M".to_string(),
            }
        );
        assert_eq!(
            status.files[1],
            GitFile {
                path: "src/new.rs".to_string(),
                orig_path: Some("src/old.rs".to_string()),
                index: 'R',
                worktree: '?',
                staged: false,
                unstaged: true,
                kind: "renamed".to_string(),
                label: "R".to_string(),
            }
        );
    }

    #[test]
    fn non_repository_workspace_maps_faithfully() {
        let result = GitStatusResult {
            workspace_id: "ws-2".to_string(),
            generation: 1,
            is_repo: false,
            root: String::new(),
            branch: String::new(),
            upstream: None,
            ahead: 0,
            behind: 0,
            operation: String::new(),
            files: Vec::new(),
            ignored: Vec::new(),
            error: None,
        };
        let status = status_from_protocol(result);
        assert!(!status.is_repo);
        assert_eq!(status.root, PathBuf::new());
        assert_eq!(status.branch, "");
        assert_eq!(status.upstream, None);
        assert_eq!(status.ahead, 0);
        assert_eq!(status.behind, 0);
        assert_eq!(status.operation, GitOperation::None);
        assert!(status.files.is_empty());
        assert!(status.ignored.is_empty());
        assert_eq!(status.error, None);
    }

    #[test]
    fn operation_strings_map_to_git_operations() {
        let cases = [
            ("", GitOperation::None),
            ("merge", GitOperation::Merge),
            ("rebase", GitOperation::Rebase),
            ("cherry-pick", GitOperation::CherryPick),
            ("revert", GitOperation::Revert),
        ];
        for (operation, expected) in cases {
            let mut result = status_result();
            result.operation = operation.to_string();
            assert_eq!(
                status_from_protocol(result).operation,
                expected,
                "operation {operation:?}"
            );
        }
    }

    #[test]
    fn unknown_operation_falls_back_to_none() {
        for operation in ["bisect", "am", "MERGE", "merge ", "cherrypick"] {
            let mut result = status_result();
            result.operation = operation.to_string();
            assert_eq!(
                status_from_protocol(result).operation,
                GitOperation::None,
                "operation {operation:?}"
            );
        }
    }

    #[test]
    fn renamed_non_utf8_and_c_quoted_paths_pass_through() {
        let mut result = status_result();
        result.files = vec![
            GitFileEntry {
                path: "\"caf\\303\\251.txt\"".to_string(),
                orig_path: Some("old name.txt".to_string()),
                index: 'R',
                worktree: ' ',
                staged: true,
                unstaged: false,
                kind: "renamed".to_string(),
                label: "R".to_string(),
            },
            GitFileEntry {
                path: "\"tab\\tname\"".to_string(),
                orig_path: Some("\"orig\\303\\251\"".to_string()),
                index: 'R',
                worktree: ' ',
                staged: true,
                unstaged: false,
                kind: "renamed".to_string(),
                label: "R".to_string(),
            },
        ];
        let status = status_from_protocol(result);
        assert_eq!(status.files[0].path, "\"caf\\303\\251.txt\"");
        assert_eq!(status.files[0].orig_path.as_deref(), Some("old name.txt"));
        assert_eq!(status.files[0].path_bytes(), b"caf\xc3\xa9.txt".to_vec());
        assert_eq!(status.files[1].path, "\"tab\\tname\"");
        assert_eq!(
            status.files[1].orig_path.as_deref(),
            Some("\"orig\\303\\251\"")
        );
        assert_eq!(status.files[1].path_bytes(), b"tab\tname".to_vec());
        assert_eq!(
            status.files[1].orig_path_bytes(),
            Some(b"orig\xc3\xa9".to_vec())
        );
    }

    #[test]
    fn commits_preserve_order_and_fields() {
        let result = GitLogResult {
            workspace_id: "ws-1".to_string(),
            generation: 4,
            commits: vec![
                GitCommitEntry {
                    hash: "bbb".to_string(),
                    author: "Ada".to_string(),
                    date: "2026-12-19T10:00:00+08:00".to_string(),
                    subject: "second".to_string(),
                },
                GitCommitEntry {
                    hash: "aaa".to_string(),
                    author: "Grace".to_string(),
                    date: "2026-12-18T09:00:00+08:00".to_string(),
                    subject: "first".to_string(),
                },
            ],
        };
        let commits = commits_from_protocol(result);
        let mapped: Vec<(&str, &str, &str, &str)> = commits
            .iter()
            .map(|commit| {
                (
                    commit.hash.as_str(),
                    commit.author.as_str(),
                    commit.date.as_str(),
                    commit.subject.as_str(),
                )
            })
            .collect();
        assert_eq!(
            mapped,
            vec![
                ("bbb", "Ada", "2026-12-19T10:00:00+08:00", "second"),
                ("aaa", "Grace", "2026-12-18T09:00:00+08:00", "first"),
            ]
        );
    }

    #[test]
    fn commit_detail_keeps_multiline_message_and_patch() {
        let message = "subject line\n\nbody line one\nbody line two\n";
        let patch =
            "diff --git a/a.txt b/a.txt\n--- a/a.txt\n+++ b/a.txt\n@@ -1 +1 @@\n-old\n+new\n";
        let detail = commit_detail_from_protocol(GitShowResult {
            workspace_id: "ws-1".to_string(),
            generation: 9,
            hash: "abc123".to_string(),
            author: "Ada <ada@example.com>".to_string(),
            date: "2026-12-19T10:00:00+08:00".to_string(),
            message: message.to_string(),
            patch: patch.to_string(),
            truncated: false,
        });
        assert_eq!(
            detail,
            CommitDetail {
                hash: "abc123".to_string(),
                author: "Ada <ada@example.com>".to_string(),
                date: "2026-12-19T10:00:00+08:00".to_string(),
                message: message.to_string(),
                patch: patch.to_string(),
            }
        );
    }

    #[test]
    fn branches_preserve_order_and_divergence() {
        let result = GitBranchesResult {
            workspace_id: "ws-1".to_string(),
            generation: 5,
            branches: vec![
                GitBranchEntry {
                    name: "main".to_string(),
                    current: true,
                    upstream: Some("origin/main".to_string()),
                    ahead: 2,
                    behind: 1,
                },
                GitBranchEntry {
                    name: "feature".to_string(),
                    current: false,
                    upstream: None,
                    ahead: 0,
                    behind: 0,
                },
                GitBranchEntry {
                    name: "release".to_string(),
                    current: false,
                    upstream: Some("origin/release".to_string()),
                    ahead: 0,
                    behind: 4,
                },
            ],
        };
        let branches = branches_from_protocol(result);
        assert_eq!(
            branches,
            vec![
                GitBranch {
                    name: "main".to_string(),
                    current: true,
                    upstream: Some("origin/main".to_string()),
                    ahead: 2,
                    behind: 1,
                },
                GitBranch {
                    name: "feature".to_string(),
                    current: false,
                    upstream: None,
                    ahead: 0,
                    behind: 0,
                },
                GitBranch {
                    name: "release".to_string(),
                    current: false,
                    upstream: Some("origin/release".to_string()),
                    ahead: 0,
                    behind: 4,
                },
            ]
        );
    }
}
