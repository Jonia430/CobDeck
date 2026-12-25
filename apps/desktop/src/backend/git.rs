//! One Git entry point for the desktop. Local calls use the same synchronous
//! core functions as RPC dispatch and return the same typed results.
use super::{Backend, FsReply, blocking};
use crate::server_backend::map_protocol_error;
use cob_git::CommitOptions;
use cob_server_core::{CoreError, NativeWorkspace, git};
use cob_server_protocol::{
    GitCommitParams, GitCommitResult, GitDiffParams, GitDiffResult, GitDiscardParams, GitLogParams,
    GitLogResult, GitPathsParams, GitPushParams, GitShowParams, GitShowResult, GitStatusResult,
};
use std::path::Path;
use std::sync::Mutex;

// Native calls are already scoped to a workspace handle. These result
// envelopes never enter a connection's workspace registry or event log.
const LOCAL: &str = "local";

fn native<T: Send + 'static>(
    workspace: &NativeWorkspace,
    write: bool,
    op: impl FnOnce(&Path) -> Result<T, CoreError> + Send + 'static,
) -> FsReply<T> {
    static WRITES: Mutex<()> = Mutex::new(());
    let root = workspace.root().to_path_buf();
    blocking(move || {
        let _guard = write.then(|| WRITES.lock().unwrap_or_else(|e| e.into_inner()));
        op(&root).map_err(|e| map_protocol_error(e.into_protocol(), &root.to_string_lossy()))
    })
}

impl Backend {
    pub(crate) fn git_status(&self) -> FsReply<GitStatusResult> {
        match self {
            Self::Server(s) => s.git_status(),
            Self::Local(w) => native(w, false, |root| git::status(LOCAL, root, 0)),
        }
    }
    pub(crate) fn git_log(&self, limit: u32) -> FsReply<GitLogResult> {
        match self {
            Self::Server(s) => s.git_log(limit),
            Self::Local(w) => native(w, false, move |root| {
                git::log(
                    LOCAL,
                    root,
                    0,
                    GitLogParams {
                        workspace_id: LOCAL.into(),
                        limit,
                    },
                )
            }),
        }
    }
    pub(crate) fn git_show(&self, revision: &str) -> FsReply<GitShowResult> {
        match self {
            Self::Server(s) => s.git_show(revision),
            Self::Local(w) => {
                let revision = revision.to_owned();
                native(w, false, move |root| {
                    git::show_native(
                        LOCAL,
                        root,
                        0,
                        GitShowParams {
                            workspace_id: LOCAL.into(),
                            revision,
                        },
                    )
                })
            }
        }
    }
    pub(crate) fn git_diff(
        &self,
        path: &str,
        orig_path: Option<&str>,
        staged: bool,
    ) -> FsReply<GitDiffResult> {
        match self {
            Self::Server(s) => s.git_diff(path, orig_path, staged),
            Self::Local(w) => {
                let params = GitDiffParams {
                    workspace_id: LOCAL.into(),
                    path: path.into(),
                    orig_path: orig_path.map(String::from),
                    staged,
                };
                native(w, false, move |root| git::diff(LOCAL, root, 0, params))
            }
        }
    }
    pub(crate) fn git_stage(&self, paths: Vec<String>, all: bool) -> FsReply<()> {
        self.update_index(paths, all, true)
    }
    pub(crate) fn git_unstage(&self, paths: Vec<String>, all: bool) -> FsReply<()> {
        self.update_index(paths, all, false)
    }
    fn update_index(&self, paths: Vec<String>, all: bool, stage: bool) -> FsReply<()> {
        match self {
            Self::Server(s) if stage => s.git_stage(paths, all),
            Self::Server(s) => s.git_unstage(paths, all),
            Self::Local(w) => native(w, true, move |root| {
                let params = GitPathsParams {
                    workspace_id: LOCAL.into(),
                    paths,
                    all,
                    idempotency_key: None,
                };
                if stage {
                    git::stage(root, params)
                } else {
                    git::unstage(root, params)
                }
                .map(|_| ())
            }),
        }
    }
    pub(crate) fn git_discard(&self, paths: Vec<String>, staged: bool) -> FsReply<()> {
        match self {
            Self::Server(s) => s.git_discard(paths, staged),
            Self::Local(w) => native(w, true, move |root| {
                git::discard(
                    root,
                    GitDiscardParams {
                        workspace_id: LOCAL.into(),
                        paths,
                        staged,
                        idempotency_key: None,
                    },
                )
                .map(|_| ())
            }),
        }
    }
    pub(crate) fn git_commit(
        &self,
        message: &str,
        options: CommitOptions,
    ) -> FsReply<GitCommitResult> {
        match self {
            Self::Server(s) => s.git_commit(message, options),
            Self::Local(w) => {
                let params = GitCommitParams {
                    workspace_id: LOCAL.into(),
                    message: message.into(),
                    amend: options.amend,
                    all: options.all,
                    sign_off: options.sign_off,
                    no_verify: options.no_verify,
                    allow_empty: options.allow_empty,
                    idempotency_key: None,
                };
                native(w, true, move |root| git::commit(LOCAL, root, params))
            }
        }
    }
    pub(crate) fn git_push(&self) -> FsReply<()> {
        match self {
            Self::Server(s) => s.git_push(),
            Self::Local(w) => native(w, true, |root| {
                git::push(
                    root,
                    GitPushParams {
                        workspace_id: LOCAL.into(),
                        idempotency_key: None,
                    },
                )
                .map(|_| ())
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn local_git_uses_workspace_root_and_shared_result_types() {
        let root = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let backend = Backend::local(root.path()).unwrap();
        let outside = Backend::local(other.path()).unwrap();
        assert!(
            std::process::Command::new("git")
                .args(["init", "--quiet"])
                .current_dir(root.path())
                .status()
                .unwrap()
                .success()
        );
        std::fs::write(root.path().join("sample.txt"), "one\n").unwrap();
        let paths = vec!["sample.txt".to_string()];
        backend
            .git_stage(paths.clone(), false)
            .resolve()
            .await
            .unwrap();
        let status = backend.git_status().resolve().await.unwrap();
        assert!(status.is_repo);
        assert!(
            status
                .files
                .iter()
                .any(|f| f.path == "sample.txt" && f.staged)
        );
        assert!(
            outside
                .git_status()
                .resolve()
                .await
                .unwrap()
                .files
                .iter()
                .all(|f| f.path != "sample.txt")
        );
        backend.git_unstage(paths, false).resolve().await.unwrap();
        assert!(
            backend
                .git_status()
                .resolve()
                .await
                .unwrap()
                .files
                .iter()
                .all(|f| !f.staged)
        );
    }
}
