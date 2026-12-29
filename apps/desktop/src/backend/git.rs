//! UI intents translated to the server's serialized Git write API.
use super::{Backend, FsReply};
use cob_server_protocol::{GitAction, GitIntegrationAction, GitIntegrationParams};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum RepoCommand {
    Action(GitAction),
    CreateBranch(String),
    SwitchBranch(String),
    DeleteBranch(String),
    NewWorktree(String),
    Integrate { operation: String, action: GitIntegrationAction, target: Option<String> },
    Push,
}

impl Backend {
    pub(crate) fn git_run(&self, command: RepoCommand) -> FsReply<()> {
        use RepoCommand::*;
        match command {
            Push => self.git_push(),
            Action(action) => self.git_action(action),
            CreateBranch(name) => self.git_branch_create(&name),
            SwitchBranch(name) => self.git_branch_switch(&name),
            DeleteBranch(name) => self.git_branch_delete(&name, false),
            NewWorktree(name) => self.git_worktree_create(&name),
            Integrate { operation, action, target } => {
                let method = match operation.as_str() {
                    "merge" => cob_server_protocol::METHOD_GIT_MERGE,
                    "rebase" => cob_server_protocol::METHOD_GIT_REBASE,
                    "cherry-pick" => cob_server_protocol::METHOD_GIT_CHERRY_PICK,
                    "revert" => cob_server_protocol::METHOD_GIT_REVERT,
                    _ => return FsReply::Ready(Err(cob_fs::FsError::Unsupported(operation))),
                };
                self.git_integrate(
                    method,
                    GitIntegrationParams {
                        workspace_id: self.workspace().id.clone(),
                        action,
                        target,
                        idempotency_key: None,
                    },
                )
            }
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
