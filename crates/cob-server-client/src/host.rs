//! Typed client API for the server host-level filesystem RPCs.
//!
//! Thin wrappers over `host.info`, `host.list_dirs` and `host.canonical_dir`.
//! Protocol errors pass through as [`ClientError::Protocol`]; a result that
//! does not match the typed DTO is [`ClientError::Malformed`].

pub use cob_server_protocol::{
    HostDirEntry, HostDirResult, HostInfoResult, HostListDirsResult, HostPathParams,
};
use cob_server_protocol::{METHOD_HOST_CANONICAL_DIR, METHOD_HOST_INFO, METHOD_HOST_LIST_DIRS};

use crate::{Client, ClientError, decode_result};

impl Client {
    /// `host.info` RPC: the server host login directory.
    pub async fn host_info(&self) -> Result<HostInfoResult, ClientError> {
        let value = self
            .request(METHOD_HOST_INFO, serde_json::json!({}))
            .await?;
        decode_result(METHOD_HOST_INFO, value)
    }

    /// `host.list_dirs` RPC: direct subdirectories of an absolute host path.
    pub async fn host_list_dirs(&self, path: &str) -> Result<HostListDirsResult, ClientError> {
        self.request_typed(
            METHOD_HOST_LIST_DIRS,
            &HostPathParams {
                path: path.to_string(),
            },
        )
        .await
    }

    /// `host.canonical_dir` RPC: canonical spelling of an absolute host
    /// directory.
    pub async fn host_canonical_dir(&self, path: &str) -> Result<HostDirResult, ClientError> {
        self.request_typed(
            METHOD_HOST_CANONICAL_DIR,
            &HostPathParams {
                path: path.to_string(),
            },
        )
        .await
    }
}
