//! File operations and conversions between protocol entries and desktop models.

use super::{ServerFs, ensure_operation, pending};
use crate::backend::{FsReply, remote_abs_path};
use cob_fs::{
    DeleteOutcome, Entry, EntryKind, FileBytes as FsFileBytes, FileContent as FsFileContent,
    FsError, LineEnding as FsLineEnding, Listing, TextEncoding as FsTextEncoding, WriteResult,
};
use cob_server_protocol::{
    CreateFileParams, CreateKind, DeleteFileParams, DeleteFileResult,
    FileBytes as ProtocolFileBytes, FileContent as ProtocolFileContent,
    FileEntry as ProtocolFileEntry, FileKind, FileListing, FilePathParams, FileWriteResult,
    LineEnding as ProtocolLineEnding, ListFilesParams, METHOD_FILES_COPY, METHOD_FILES_CREATE,
    METHOD_FILES_DELETE, METHOD_FILES_LIST, METHOD_FILES_READ, METHOD_FILES_READ_BYTES,
    METHOD_FILES_RENAME, METHOD_FILES_RESTORE_TRASH, METHOD_FILES_STAT, METHOD_FILES_WRITE,
    OperationResult, RestoreTrashParams, TextEncoding as ProtocolTextEncoding, TransferFileParams,
    WriteFileParams, decode_file_bytes,
};
use std::path::PathBuf;

impl ServerFs {
    pub(crate) fn list(&self, path: &str, show_hidden: bool) -> FsReply<Listing> {
        let backend = self.clone();
        let path = path.to_string();
        pending(async move {
            let listing: FileListing = backend
                .request(
                    METHOD_FILES_LIST,
                    &ListFilesParams {
                        workspace_id: backend.workspace.id.clone(),
                        path: path.clone(),
                        show_hidden,
                    },
                    &path,
                )
                .await?;
            Ok(listing_from_protocol(&backend.workspace.root, listing))
        })
    }

    pub(crate) fn stat(&self, path: &str) -> FsReply<Entry> {
        let backend = self.clone();
        let path = path.to_string();
        pending(async move {
            let entry: ProtocolFileEntry = backend
                .request(
                    METHOD_FILES_STAT,
                    &FilePathParams {
                        workspace_id: backend.workspace.id.clone(),
                        path: path.clone(),
                    },
                    &path,
                )
                .await?;
            Ok(entry_from_protocol(&backend.workspace.root, entry))
        })
    }

    /// Whether an entry exists, treating a server `not_found` reply as
    /// `false` just like the local backend.
    pub(crate) fn exists(&self, path: &str) -> FsReply<bool> {
        let backend = self.clone();
        let path = path.to_string();
        pending(async move {
            let result: Result<ProtocolFileEntry, FsError> = backend
                .request(
                    METHOD_FILES_STAT,
                    &FilePathParams {
                        workspace_id: backend.workspace.id.clone(),
                        path: path.clone(),
                    },
                    &path,
                )
                .await;
            match result {
                Ok(_) => Ok(true),
                Err(FsError::NotFound(_)) => Ok(false),
                Err(error) => Err(error),
            }
        })
    }

    pub(crate) fn read_file(&self, path: &str) -> FsReply<FsFileContent> {
        let backend = self.clone();
        let path = path.to_string();
        pending(async move {
            let content: ProtocolFileContent = backend
                .request(
                    METHOD_FILES_READ,
                    &FilePathParams {
                        workspace_id: backend.workspace.id.clone(),
                        path: path.clone(),
                    },
                    &path,
                )
                .await?;
            Ok(content_from_protocol(&backend.workspace.root, content))
        })
    }

    pub(crate) fn read_bytes(&self, path: &str) -> FsReply<FsFileBytes> {
        let backend = self.clone();
        let path = path.to_string();
        pending(async move {
            let raw: ProtocolFileBytes = backend
                .request(
                    METHOD_FILES_READ_BYTES,
                    &FilePathParams {
                        workspace_id: backend.workspace.id.clone(),
                        path: path.clone(),
                    },
                    &path,
                )
                .await?;
            file_bytes_from_protocol(raw)
        })
    }

    pub(crate) fn write_file_encoded(
        &self,
        path: &str,
        text: &str,
        encoding: FsTextEncoding,
        eol: FsLineEnding,
        expected_etag: Option<&str>,
        force: bool,
    ) -> FsReply<WriteResult> {
        let backend = self.clone();
        let path = path.to_string();
        let text = text.to_string();
        let expected_etag = expected_etag.map(str::to_string);
        pending(async move {
            let params = WriteFileParams {
                workspace_id: backend.workspace.id.clone(),
                path: path.clone(),
                text,
                encoding: Some(encoding_to_protocol(encoding)),
                eol: Some(eol_to_protocol(eol)),
                expected_etag,
                force,
                idempotency_key: None,
            };
            let written: FileWriteResult =
                backend.request(METHOD_FILES_WRITE, &params, &path).await?;
            Ok(write_result_from_protocol(written))
        })
    }

    pub(crate) fn create_file(&self, path: &str) -> FsReply<()> {
        self.create(path, CreateKind::File)
    }

    pub(crate) fn create_dir(&self, path: &str) -> FsReply<()> {
        self.create(path, CreateKind::Dir)
    }

    fn create(&self, path: &str, kind: CreateKind) -> FsReply<()> {
        let backend = self.clone();
        let path = path.to_string();
        pending(async move {
            let params = CreateFileParams {
                workspace_id: backend.workspace.id.clone(),
                path: path.clone(),
                kind,
                idempotency_key: None,
            };
            let _entry: ProtocolFileEntry =
                backend.request(METHOD_FILES_CREATE, &params, &path).await?;
            Ok(())
        })
    }

    pub(crate) fn rename(&self, from: &str, to: &str) -> FsReply<()> {
        let backend = self.clone();
        let from = from.to_string();
        let to = to.to_string();
        pending(async move {
            let params = TransferFileParams {
                workspace_id: backend.workspace.id.clone(),
                from,
                to: to.clone(),
                idempotency_key: None,
            };
            let result: OperationResult =
                backend.request(METHOD_FILES_RENAME, &params, &to).await?;
            ensure_operation(result, "rename")
        })
    }

    pub(crate) fn copy(&self, from: &str, to: &str) -> FsReply<()> {
        let backend = self.clone();
        let from = from.to_string();
        let to = to.to_string();
        pending(async move {
            let params = TransferFileParams {
                workspace_id: backend.workspace.id.clone(),
                from,
                to: to.clone(),
                idempotency_key: None,
            };
            let result: OperationResult = backend.request(METHOD_FILES_COPY, &params, &to).await?;
            ensure_operation(result, "copy")
        })
    }

    /// Delete one entry. `trash` asks the server to move it to the host's
    /// system trash; the outcome mirrors the server's `recycled` flag. A reply
    /// with `ok = false` is an error.
    pub(crate) fn delete(
        &self,
        path: &str,
        recursive: bool,
        trash: bool,
    ) -> FsReply<DeleteOutcome> {
        let backend = self.clone();
        let path = path.to_string();
        pending(async move {
            let params = DeleteFileParams {
                workspace_id: backend.workspace.id.clone(),
                path: path.clone(),
                recursive,
                trash,
                idempotency_key: None,
            };
            let result: DeleteFileResult =
                backend.request(METHOD_FILES_DELETE, &params, &path).await?;
            if !result.ok {
                return Err(FsError::Io("server did not complete delete".to_string()));
            }
            Ok(if result.recycled {
                DeleteOutcome::Recycled
            } else {
                DeleteOutcome::Permanent
            })
        })
    }

    /// Restore the most recently trashed copy of `path` through
    /// `files.restore_trash`.
    pub(crate) fn restore_trash(&self, path: &str) -> FsReply<()> {
        let backend = self.clone();
        let path = path.to_string();
        pending(async move {
            let params = RestoreTrashParams {
                workspace_id: backend.workspace.id.clone(),
                path: path.clone(),
            };
            let result: OperationResult = backend
                .request(METHOD_FILES_RESTORE_TRASH, &params, &path)
                .await?;
            ensure_operation(result, "restore trash")
        })
    }
}

fn listing_from_protocol(root: &str, listing: FileListing) -> Listing {
    let abs_path = PathBuf::from(remote_abs_path(root, &listing.path));
    Listing {
        path: listing.path,
        abs_path,
        entries: listing
            .entries
            .into_iter()
            .map(|entry| entry_from_protocol(root, entry))
            .collect(),
        truncated: listing.truncated,
    }
}

fn entry_from_protocol(root: &str, entry: ProtocolFileEntry) -> Entry {
    let abs_path = PathBuf::from(remote_abs_path(root, &entry.path));
    Entry {
        name: entry.name,
        path: entry.path,
        abs_path,
        kind: entry_kind_from_protocol(entry.kind),
        size: entry.size,
        mtime: entry.mtime,
        has_children: entry.has_children,
    }
}

fn content_from_protocol(root: &str, content: ProtocolFileContent) -> FsFileContent {
    let abs_path = PathBuf::from(remote_abs_path(root, &content.path));
    FsFileContent {
        path: content.path,
        abs_path,
        // Server paths are not local workspace paths; containment and image
        // resolution must never treat them as one.
        root: None,
        text: content.text,
        etag: content.etag,
        mtime: content.mtime,
        size: content.size,
        language: content.language,
        binary: content.binary,
        image: content.image,
        truncated: content.truncated,
        line_count: content.line_count,
        encoding: encoding_from_protocol(content.encoding),
        eol: eol_from_protocol(content.eol),
    }
}

fn file_bytes_from_protocol(raw: ProtocolFileBytes) -> Result<FsFileBytes, FsError> {
    let bytes = decode_file_bytes(&raw.data).map_err(|error| FsError::Io(error.message))?;
    Ok(FsFileBytes {
        path: raw.path,
        bytes,
        etag: raw.etag,
        mtime: raw.mtime,
        size: raw.size,
    })
}

pub(super) fn write_result_from_protocol(written: FileWriteResult) -> WriteResult {
    WriteResult {
        etag: written.etag,
        mtime: written.mtime,
        size: written.size,
        line_count: written.line_count,
    }
}

pub(super) fn entry_kind_from_protocol(kind: FileKind) -> EntryKind {
    match kind {
        FileKind::File => EntryKind::File,
        FileKind::Dir => EntryKind::Dir,
        FileKind::Symlink => EntryKind::Symlink,
        FileKind::Other => EntryKind::Other,
    }
}

fn encoding_from_protocol(encoding: ProtocolTextEncoding) -> FsTextEncoding {
    match encoding {
        ProtocolTextEncoding::Utf8 => FsTextEncoding::Utf8,
        ProtocolTextEncoding::Utf8Bom => FsTextEncoding::Utf8Bom,
        ProtocolTextEncoding::Utf16Le => FsTextEncoding::Utf16Le,
        ProtocolTextEncoding::Utf16Be => FsTextEncoding::Utf16Be,
    }
}

fn encoding_to_protocol(encoding: FsTextEncoding) -> ProtocolTextEncoding {
    match encoding {
        FsTextEncoding::Utf8 => ProtocolTextEncoding::Utf8,
        FsTextEncoding::Utf8Bom => ProtocolTextEncoding::Utf8Bom,
        FsTextEncoding::Utf16Le => ProtocolTextEncoding::Utf16Le,
        FsTextEncoding::Utf16Be => ProtocolTextEncoding::Utf16Be,
    }
}

fn eol_from_protocol(eol: ProtocolLineEnding) -> FsLineEnding {
    match eol {
        ProtocolLineEnding::Lf => FsLineEnding::Lf,
        ProtocolLineEnding::Crlf => FsLineEnding::Crlf,
        ProtocolLineEnding::Cr => FsLineEnding::Cr,
    }
}

fn eol_to_protocol(eol: FsLineEnding) -> ProtocolLineEnding {
    match eol {
        FsLineEnding::Lf => ProtocolLineEnding::Lf,
        FsLineEnding::Crlf => ProtocolLineEnding::Crlf,
        FsLineEnding::Cr => ProtocolLineEnding::Cr,
    }
}

#[cfg(test)]
mod tests;
