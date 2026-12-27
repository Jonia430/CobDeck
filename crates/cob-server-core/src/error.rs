//! Domain errors mapped onto stable protocol error codes.

use cob_fs::FsError;
use cob_git::{GitError, GitErrorKind};
use cob_server_protocol::{ErrorCode, FileRevision, ProtocolError};

/// Failure of a core operation, already classified for the wire protocol.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CoreError {
    pub code: ErrorCode,
    pub message: String,
    pub retryable: bool,
    pub file_revision: Option<FileRevision>,
}

impl CoreError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            retryable: false,
            file_revision: None,
        }
    }

    pub fn retryable(mut self) -> Self {
        self.retryable = true;
        self
    }

    pub fn invalid_params(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::InvalidParams, message)
    }

    pub fn workspace_not_found(id: &str) -> Self {
        Self::new(ErrorCode::NotFound, format!("workspace is not open: {id}"))
    }

    pub fn from_fs(error: FsError) -> Self {
        match error {
            FsError::PermissionDenied(message) => Self::new(ErrorCode::PermissionDenied, message),
            FsError::NotADirectory(path) => {
                Self::new(ErrorCode::NotADirectory, format!("not a directory: {path}"))
            }
            FsError::BadPath(path) => {
                Self::new(ErrorCode::InvalidParams, format!("invalid path: {path}"))
            }
            FsError::NotFound(path) => Self::new(ErrorCode::NotFound, format!("not found: {path}")),
            FsError::Exists(path) => {
                Self::new(ErrorCode::AlreadyExists, format!("already exists: {path}"))
            }
            FsError::NotEmpty(path) => Self::new(
                ErrorCode::NotEmpty,
                format!("directory is not empty: {path}"),
            ),
            FsError::IsDirectory(path) => {
                Self::new(ErrorCode::IsDirectory, format!("is a directory: {path}"))
            }
            FsError::TooLarge(path) => {
                Self::new(ErrorCode::TooLarge, format!("file is too large: {path}"))
            }
            FsError::Conflict {
                current_etag,
                mtime,
                size,
            } => {
                let mut error = Self::new(
                    ErrorCode::Conflict,
                    format!(
                        "file changed on disk (etag {current_etag}, mtime {mtime}, size {size})"
                    ),
                )
                .retryable();
                error.file_revision = Some(FileRevision {
                    current_etag,
                    mtime,
                    size,
                });
                error
            }
            FsError::Unsupported(operation) => Self::new(
                ErrorCode::Unsupported,
                format!("not supported: {operation}"),
            ),
            FsError::Io(message) => {
                if looks_like_permission_denied(&message) {
                    Self::new(ErrorCode::PermissionDenied, message)
                } else {
                    Self::new(ErrorCode::Internal, message)
                }
            }
        }
    }

    pub fn from_git(error: GitError) -> Self {
        match error.kind() {
            GitErrorKind::PermissionDenied => {
                Self::new(ErrorCode::PermissionDenied, error.message().to_string())
            }
            GitErrorKind::NotInIndex => Self::new(ErrorCode::NotFound, error.message().to_string()),
            GitErrorKind::UnknownRevision => {
                Self::new(ErrorCode::InvalidParams, error.message().to_string())
            }
            GitErrorKind::Git => {
                let message = error.message();
                if is_not_repository_message(message) {
                    Self::new(ErrorCode::NotARepository, message.to_string())
                } else if let Some(code) = classify_git_message(message) {
                    Self::new(code, message.to_string())
                } else {
                    Self::new(ErrorCode::Internal, message.to_string())
                }
            }
            GitErrorKind::Io => Self::new(ErrorCode::Internal, error.message().to_string()),
        }
    }

    pub fn into_protocol(self) -> ProtocolError {
        let mut error = ProtocolError::new(self.code, self.message);
        error.file_revision = self.file_revision;
        if self.retryable {
            error = error.retryable();
        }
        error
    }
}

impl From<CoreError> for ProtocolError {
    fn from(error: CoreError) -> Self {
        error.into_protocol()
    }
}

impl std::fmt::Display for CoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code.as_str(), self.message)
    }
}

impl std::error::Error for CoreError {}

fn looks_like_permission_denied(message: &str) -> bool {
    let lower = message.to_lowercase();
    lower.contains("permission denied") || lower.contains("access is denied")
}

pub(crate) fn is_not_repository_message(message: &str) -> bool {
    let lower = message.to_lowercase();
    lower.contains("not a git")
        || lower.contains("not a repository")
        || lower.contains("could not find repository")
}

/// Map the common system-Git failure messages onto protocol error codes.
/// Git has no machine-readable failure channel, so this mirrors the message
/// classification `cob-git` already uses for a few capabilities.
fn classify_git_message(message: &str) -> Option<ErrorCode> {
    let lower = message.to_lowercase();
    if lower.contains("already exists") || lower.contains("already been created") {
        return Some(ErrorCode::AlreadyExists);
    }
    if lower.contains("permission denied") || lower.contains("authentication failed") {
        return Some(ErrorCode::PermissionDenied);
    }
    if lower.contains("no upstream branch")
        || lower.contains("has no upstream branch")
        || lower.contains("no configured push destination")
    {
        return Some(ErrorCode::InvalidParams);
    }
    if lower.contains("non-fast-forward")
        || lower.contains("fetch first")
        || lower.contains("failed to push some refs")
        || lower.contains("rejected")
    {
        return Some(ErrorCode::Conflict);
    }
    if lower.contains("nothing to commit")
        || lower.contains("nothing added to commit")
        || lower.contains("no changes added to commit")
        || lower.contains("not fully merged")
        || lower.contains("would be overwritten")
        || lower.contains("would be removed by checkout")
        || (lower.contains("local changes")
            && (lower.contains("overwritten") || lower.contains("removed")))
    {
        return Some(ErrorCode::Conflict);
    }
    if lower.contains("did not match any file")
        || (lower.contains("pathspec") && lower.contains("did not match"))
        || lower.contains("invalid reference")
    {
        return Some(ErrorCode::NotFound);
    }
    if lower.contains("invalid branch")
        || lower.contains("invalid revision")
        || lower.contains("unsafe git path")
        || lower.contains("commit message is")
        || lower.contains("not something we can merge")
        || lower.contains("bad revision")
        || lower.contains("unknown revision")
    {
        return Some(ErrorCode::InvalidParams);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn localized_io_errors_keep_their_kind_on_the_wire() {
        use std::io::ErrorKind;
        for (kind, code) in [
            (ErrorKind::PermissionDenied, ErrorCode::PermissionDenied),
            (ErrorKind::ReadOnlyFilesystem, ErrorCode::PermissionDenied),
            (ErrorKind::NotADirectory, ErrorCode::NotADirectory),
            (ErrorKind::DirectoryNotEmpty, ErrorCode::NotEmpty),
            (ErrorKind::AlreadyExists, ErrorCode::AlreadyExists),
        ] {
            let error = std::io::Error::new(kind, "操作失败");
            let wire = CoreError::from_fs(error.into()).into_protocol();
            assert_eq!(wire.code, code);
            assert!(wire.file_revision.is_none());
        }
    }
}
