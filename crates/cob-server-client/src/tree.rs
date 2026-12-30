//! Workspace tree RPCs are always routed through the session host on a split client.

use super::{Client, ClientError};
use cob_server_protocol::{
    CloseWorkspaceParams, DEFAULT_SESSION, METHOD_TREE_ATTACH, METHOD_TREE_DELETE,
    METHOD_TREE_DETACH, METHOD_TREE_RENAME, METHOD_TREE_RETENTION, METHOD_TREE_UPDATE,
    SessionSnapshot, TreeAttach, TreeRename, TreeRetention, TreeUpdate,
};

impl Client {
    pub async fn attach_tree(&self) -> Result<SessionSnapshot, ClientError> {
        self.request_typed(
            METHOD_TREE_ATTACH,
            &TreeAttach {
                session_id: DEFAULT_SESSION.into(),
            },
        )
        .await
    }

    pub async fn update_tree(&self, change: &TreeUpdate) -> Result<u64, ClientError> {
        self.request_typed(METHOD_TREE_UPDATE, change).await
    }

    pub async fn rename_tree_workspace(
        &self,
        workspace_id: String,
        name: String,
    ) -> Result<bool, ClientError> {
        self.request_typed(METHOD_TREE_RENAME, &TreeRename { workspace_id, name })
            .await
    }

    pub async fn delete_workspace(&self, workspace_id: String) -> Result<bool, ClientError> {
        self.request_typed(METHOD_TREE_DELETE, &CloseWorkspaceParams { workspace_id })
            .await
    }

    pub async fn detach_workspace(&self, workspace_id: String) -> Result<bool, ClientError> {
        self.request_typed(METHOD_TREE_DETACH, &CloseWorkspaceParams { workspace_id })
            .await
    }

    pub async fn set_tree_retention(&self, idle_days: u32) -> Result<bool, ClientError> {
        self.request_typed(METHOD_TREE_RETENTION, &TreeRetention { idle_days })
            .await
    }
}
