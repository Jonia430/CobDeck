//! Git queries and write RPCs for an already opened server workspace.

use super::{ServerFs, ensure_operation, pending};
use crate::backend::FsReply;
use cob_git::CommitOptions;
use cob_server_protocol::{
    GitBranchDeleteParams, GitBranchParams, GitBranchesParams, GitBranchesResult, GitCommitParams,
    GitCommitResult, GitDiffParams, GitDiffResult, GitDiscardParams, GitLogParams, GitLogResult,
    GitPathsParams, GitPushParams, GitShowParams, GitShowResult, GitStatusParams, GitStatusResult,
    METHOD_GIT_BRANCH_CREATE, METHOD_GIT_BRANCH_DELETE, METHOD_GIT_BRANCH_SWITCH,
    METHOD_GIT_BRANCHES, METHOD_GIT_COMMIT, METHOD_GIT_DIFF, METHOD_GIT_DISCARD, METHOD_GIT_LOG,
    METHOD_GIT_PUSH, METHOD_GIT_SHOW, METHOD_GIT_STAGE, METHOD_GIT_STATUS, METHOD_GIT_UNSTAGE,
    OperationResult,
};

impl ServerFs {
    /// `git.status` for the bound workspace.
    pub(crate) fn git_status(&self) -> FsReply<GitStatusResult> {
        let backend = self.clone();
        pending(async move {
            backend
                .request(
                    METHOD_GIT_STATUS,
                    &GitStatusParams {
                        workspace_id: backend.workspace.id.clone(),
                    },
                    &backend.workspace.root,
                )
                .await
        })
    }

    /// `git.diff` for one workspace-relative path.
    pub(crate) fn git_diff(
        &self,
        path: &str,
        orig_path: Option<&str>,
        staged: bool,
    ) -> FsReply<GitDiffResult> {
        let backend = self.clone();
        let path = path.to_string();
        let orig_path = orig_path.map(str::to_string);
        pending(async move {
            let params = GitDiffParams {
                workspace_id: backend.workspace.id.clone(),
                path: path.clone(),
                orig_path,
                staged,
            };
            backend.request(METHOD_GIT_DIFF, &params, &path).await
        })
    }

    /// `git.log` limited to `limit` commits.
    pub(crate) fn git_log(&self, limit: u32, offset: u32) -> FsReply<GitLogResult> {
        let backend = self.clone();
        pending(async move {
            backend
                .request(
                    METHOD_GIT_LOG,
                    &GitLogParams {
                        offset,
                        workspace_id: backend.workspace.id.clone(),
                        limit,
                    },
                    &backend.workspace.root,
                )
                .await
        })
    }

    /// `git.show` for one revision.
    pub(crate) fn git_show(&self, revision: &str) -> FsReply<GitShowResult> {
        let backend = self.clone();
        let revision = revision.to_string();
        pending(async move {
            if backend.client.is_local() {
                return backend
                    .request(
                        METHOD_GIT_SHOW,
                        &serde_json::json!({
                            "workspace_id": backend.workspace.id,
                            "revision": revision,
                            "allow_large": true,
                        }),
                        &revision,
                    )
                    .await;
            }
            backend
                .request(
                    METHOD_GIT_SHOW,
                    &GitShowParams {
                        workspace_id: backend.workspace.id.clone(),
                        revision: revision.clone(),
                    },
                    &revision,
                )
                .await
        })
    }

    /// `git.branches` for the bound workspace.
    pub(crate) fn git_branches(&self) -> FsReply<GitBranchesResult> {
        let backend = self.clone();
        pending(async move {
            backend
                .request(
                    METHOD_GIT_BRANCHES,
                    &GitBranchesParams {
                        workspace_id: backend.workspace.id.clone(),
                    },
                    &backend.workspace.root,
                )
                .await
        })
    }

    pub(crate) fn git_repository(&self) -> FsReply<cob_server_protocol::GitRepository> {
        let backend = self.clone();
        pending(async move {
            let params = GitBranchesParams {
                workspace_id: backend.workspace.id.clone(),
            };
            backend
                .request(
                    cob_server_protocol::METHOD_GIT_REPOSITORY,
                    &params,
                    backend.root(),
                )
                .await
        })
    }

    pub(crate) fn git_stash_show(&self, revision: String) -> FsReply<GitShowResult> {
        let backend = self.clone();
        pending(async move {
            let params = GitShowParams {
                workspace_id: backend.workspace.id.clone(),
                revision,
            };
            backend
                .request(
                    cob_server_protocol::METHOD_GIT_STASH_SHOW,
                    &params,
                    backend.root(),
                )
                .await
        })
    }

    pub(crate) fn git_action(&self, action: cob_server_protocol::GitAction) -> FsReply<()> {
        let backend = self.clone();
        pending(async move {
            let params = cob_server_protocol::GitActionParams {
                workspace_id: backend.workspace.id.clone(),
                action,
                idempotency_key: None,
            };
            let result = backend
                .request(
                    cob_server_protocol::METHOD_GIT_ACTION,
                    &params,
                    backend.root(),
                )
                .await?;
            ensure_operation(result, "git action")
        })
    }

    pub(crate) fn git_integrate(
        &self,
        method: &'static str,
        mut params: cob_server_protocol::GitIntegrationParams,
    ) -> FsReply<()> {
        let backend = self.clone();
        params.workspace_id.clone_from(&backend.workspace.id);
        pending(async move {
            let result = backend.request(method, &params, backend.root()).await?;
            ensure_operation(result, method)
        })
    }

    /// `git.stage` for `paths`, or every change when `all` is set.
    ///
    /// Sends no idempotency key (`idempotency_key: None`, omitted on the wire).
    pub(crate) fn git_stage(&self, paths: Vec<String>, all: bool) -> FsReply<()> {
        let backend = self.clone();
        pending(async move {
            let params = GitPathsParams {
                workspace_id: backend.workspace.id.clone(),
                paths,
                all,
                idempotency_key: None,
            };
            let result: OperationResult = backend
                .request(METHOD_GIT_STAGE, &params, &backend.workspace.root)
                .await?;
            ensure_operation(result, "stage")
        })
    }

    /// `git.unstage` for `paths`, or every staged change when `all` is set.
    ///
    /// Sends no idempotency key (`idempotency_key: None`, omitted on the wire).
    pub(crate) fn git_unstage(&self, paths: Vec<String>, all: bool) -> FsReply<()> {
        let backend = self.clone();
        pending(async move {
            let params = GitPathsParams {
                workspace_id: backend.workspace.id.clone(),
                paths,
                all,
                idempotency_key: None,
            };
            let result: OperationResult = backend
                .request(METHOD_GIT_UNSTAGE, &params, &backend.workspace.root)
                .await?;
            ensure_operation(result, "unstage")
        })
    }

    /// `git.discard` for `paths`; `staged` also resets the index copy.
    ///
    /// Sends no idempotency key (`idempotency_key: None`, omitted on the wire).
    pub(crate) fn git_discard(&self, paths: Vec<String>, staged: bool) -> FsReply<()> {
        let backend = self.clone();
        pending(async move {
            let params = GitDiscardParams {
                workspace_id: backend.workspace.id.clone(),
                paths,
                staged,
                idempotency_key: None,
            };
            let result: OperationResult = backend
                .request(METHOD_GIT_DISCARD, &params, &backend.workspace.root)
                .await?;
            ensure_operation(result, "discard")
        })
    }

    /// `git.commit` with `message` and the shared commit flags.
    ///
    /// Sends no idempotency key (`idempotency_key: None`, omitted on the wire).
    pub(crate) fn git_commit(
        &self,
        message: &str,
        options: CommitOptions,
    ) -> FsReply<GitCommitResult> {
        let backend = self.clone();
        let message = message.to_string();
        pending(async move {
            let params = GitCommitParams {
                workspace_id: backend.workspace.id.clone(),
                message,
                amend: options.amend,
                all: options.all,
                sign_off: options.sign_off,
                no_verify: options.no_verify,
                allow_empty: options.allow_empty,
                idempotency_key: None,
            };
            backend
                .request(METHOD_GIT_COMMIT, &params, &backend.workspace.root)
                .await
        })
    }

    /// `git.push` for the bound workspace.
    ///
    /// Sends no idempotency key (`idempotency_key: None`, omitted on the wire).
    pub(crate) fn git_push(&self) -> FsReply<()> {
        let backend = self.clone();
        pending(async move {
            let params = GitPushParams {
                workspace_id: backend.workspace.id.clone(),
                idempotency_key: None,
            };
            let result: OperationResult = backend
                .request(METHOD_GIT_PUSH, &params, &backend.workspace.root)
                .await?;
            ensure_operation(result, "push")
        })
    }

    /// `git.branch.create` for `name` (creates and checks out the branch).
    ///
    /// Sends no idempotency key (`idempotency_key: None`, omitted on the wire).
    pub(crate) fn git_branch_create(&self, name: &str) -> FsReply<()> {
        self.git_create(name, METHOD_GIT_BRANCH_CREATE)
    }

    pub(crate) fn git_worktree_create(&self, name: &str) -> FsReply<()> {
        self.git_create(name, cob_server_protocol::METHOD_GIT_WORKTREE_CREATE)
    }

    fn git_create(&self, name: &str, method: &'static str) -> FsReply<()> {
        let backend = self.clone();
        let name = name.to_string();
        pending(async move {
            let params = GitBranchParams {
                workspace_id: backend.workspace.id.clone(),
                name,
                idempotency_key: None,
            };
            let result: OperationResult = backend
                .request(method, &params, &backend.workspace.root)
                .await?;
            ensure_operation(result, method)
        })
    }

    /// `git.branch.switch` to `name`.
    ///
    /// Sends no idempotency key (`idempotency_key: None`, omitted on the wire).
    pub(crate) fn git_branch_switch(&self, name: &str) -> FsReply<()> {
        let backend = self.clone();
        let name = name.to_string();
        pending(async move {
            let params = GitBranchParams {
                workspace_id: backend.workspace.id.clone(),
                name,
                idempotency_key: None,
            };
            let result: OperationResult = backend
                .request(METHOD_GIT_BRANCH_SWITCH, &params, &backend.workspace.root)
                .await?;
            ensure_operation(result, "branch switch")
        })
    }

    /// `git.branch.delete` for `name`; `force` allows deleting unmerged branches.
    ///
    /// Sends no idempotency key (`idempotency_key: None`, omitted on the wire).
    pub(crate) fn git_branch_delete(&self, name: &str, force: bool) -> FsReply<()> {
        let backend = self.clone();
        let name = name.to_string();
        pending(async move {
            let params = GitBranchDeleteParams {
                workspace_id: backend.workspace.id.clone(),
                name,
                force,
                idempotency_key: None,
            };
            let result: OperationResult = backend
                .request(METHOD_GIT_BRANCH_DELETE, &params, &backend.workspace.root)
                .await?;
            ensure_operation(result, "branch delete")
        })
    }
}
