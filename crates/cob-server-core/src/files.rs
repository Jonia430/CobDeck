//! Workspace-scoped file RPCs backed by `cob-fs`.
//!
//! Every path is workspace-relative; containment, atomic saves, encoding and
//! line-ending preservation stay in `cob-fs` so local and server behaviour
//! cannot drift.

use cob_fs::{
    DeleteOutcome, Entry, EntryKind, FileContent as FsFileContent, LineEnding as FsLineEnding,
    Listing, LocalFs, TextEncoding as FsTextEncoding,
};
use cob_server_protocol::{
    CreateFileParams, CreateKind, DeleteFileParams, DeleteFileResult, ErrorCode, FileBytes,
    FileContent, FileEntry, FileKind, FileListing, FileWriteResult, LineEnding, ListFilesParams,
    MAX_FILE_BYTES, OperationResult, RestoreTrashParams, TextEncoding, TransferFileParams,
    WriteFileParams, encode_file_bytes,
};

use crate::error::CoreError;

pub(crate) fn list(
    workspace_id: &str,
    fs: &LocalFs,
    params: ListFilesParams,
) -> Result<FileListing, CoreError> {
    let listing = fs
        .list(&params.path, params.show_hidden)
        .map_err(CoreError::from_fs)?;
    Ok(file_listing(workspace_id, listing))
}

pub(crate) fn stat(_workspace_id: &str, fs: &LocalFs, path: &str) -> Result<FileEntry, CoreError> {
    let entry = fs.stat(path).map_err(CoreError::from_fs)?;
    Ok(file_entry(entry))
}

pub(crate) fn read(workspace_id: &str, fs: &LocalFs, path: &str) -> Result<FileContent, CoreError> {
    let content = fs.read_file(path).map_err(CoreError::from_fs)?;
    Ok(file_content(workspace_id, content))
}

pub(crate) fn read_bytes(
    workspace_id: &str,
    fs: &LocalFs,
    path: &str,
) -> Result<FileBytes, CoreError> {
    let entry = fs.stat(path).map_err(CoreError::from_fs)?;
    if entry.size.is_some_and(|size| size > MAX_FILE_BYTES) {
        return Err(too_large_for_inline(path));
    }
    let raw = fs.read_bytes_meta(path).map_err(CoreError::from_fs)?;
    if raw.size > MAX_FILE_BYTES || raw.bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(too_large_for_inline(path));
    }
    Ok(FileBytes {
        workspace_id: workspace_id.to_string(),
        path: raw.path,
        etag: raw.etag,
        mtime: raw.mtime,
        size: raw.size,
        data: encode_file_bytes(&raw.bytes),
    })
}

fn too_large_for_inline(path: &str) -> CoreError {
    CoreError::new(
        ErrorCode::TooLarge,
        format!("file exceeds the {MAX_FILE_BYTES}-byte inline limit: {path}"),
    )
}

pub(crate) fn write(
    workspace_id: &str,
    fs: &LocalFs,
    params: WriteFileParams,
) -> Result<FileWriteResult, CoreError> {
    let encoding = params
        .encoding
        .map(encoding_from_protocol)
        .unwrap_or_default();
    let eol = params.eol.map(eol_from_protocol).unwrap_or_default();
    let result = fs
        .write_file_encoded(
            &params.path,
            &params.text,
            encoding,
            eol,
            params.expected_etag.as_deref(),
            params.force,
        )
        .map_err(CoreError::from_fs)?;
    Ok(FileWriteResult {
        workspace_id: workspace_id.to_string(),
        path: params.path,
        etag: result.etag,
        mtime: result.mtime,
        size: result.size,
        line_count: result.line_count,
    })
}

pub(crate) fn create(
    workspace_id: &str,
    fs: &LocalFs,
    params: CreateFileParams,
) -> Result<FileEntry, CoreError> {
    let _ = workspace_id;
    let entry = match params.kind {
        CreateKind::File => fs.create_file(&params.path),
        CreateKind::Dir => fs.create_dir(&params.path),
    }
    .map_err(CoreError::from_fs)?;
    Ok(file_entry(entry))
}

pub(crate) fn rename(
    fs: &LocalFs,
    params: TransferFileParams,
) -> Result<OperationResult, CoreError> {
    let _ = &params.workspace_id;
    fs.rename(&params.from, &params.to)
        .map_err(CoreError::from_fs)?;
    Ok(OperationResult::ok())
}

pub(crate) fn copy(fs: &LocalFs, params: TransferFileParams) -> Result<OperationResult, CoreError> {
    let _ = &params.workspace_id;
    fs.copy(&params.from, &params.to)
        .map_err(CoreError::from_fs)?;
    Ok(OperationResult::ok())
}

pub(crate) fn delete(
    fs: &LocalFs,
    params: DeleteFileParams,
) -> Result<DeleteFileResult, CoreError> {
    let _ = &params.workspace_id;
    if params.trash {
        let outcome = fs
            .delete_to_trash(&params.path)
            .map_err(CoreError::from_fs)?;
        return Ok(DeleteFileResult::ok(matches!(
            outcome,
            DeleteOutcome::Recycled
        )));
    }
    fs.delete(&params.path, params.recursive)
        .map_err(CoreError::from_fs)?;
    Ok(DeleteFileResult::permanent())
}

pub(crate) fn restore_trash(
    fs: &LocalFs,
    params: RestoreTrashParams,
) -> Result<OperationResult, CoreError> {
    let _ = &params.workspace_id;
    fs.restore_from_trash(&params.path)
        .map_err(CoreError::from_fs)?;
    Ok(OperationResult::ok())
}

fn file_listing(workspace_id: &str, listing: Listing) -> FileListing {
    FileListing {
        workspace_id: workspace_id.to_string(),
        path: listing.path,
        entries: listing.entries.into_iter().map(file_entry).collect(),
        truncated: listing.truncated,
    }
}

fn file_entry(entry: Entry) -> FileEntry {
    FileEntry {
        name: entry.name,
        path: entry.path,
        kind: file_kind(entry.kind),
        size: entry.size,
        mtime: entry.mtime,
        has_children: entry.has_children,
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

fn file_content(workspace_id: &str, content: FsFileContent) -> FileContent {
    FileContent {
        workspace_id: workspace_id.to_string(),
        path: content.path,
        etag: content.etag,
        mtime: content.mtime,
        size: content.size,
        language: content.language,
        binary: content.binary,
        image: content.image,
        truncated: content.truncated,
        line_count: content.line_count,
        encoding: encoding_to_protocol(content.encoding),
        eol: eol_to_protocol(content.eol),
        text: content.text,
    }
}

fn encoding_to_protocol(encoding: FsTextEncoding) -> TextEncoding {
    match encoding {
        FsTextEncoding::Utf8 => TextEncoding::Utf8,
        FsTextEncoding::Utf8Bom => TextEncoding::Utf8Bom,
        FsTextEncoding::Utf16Le => TextEncoding::Utf16Le,
        FsTextEncoding::Utf16Be => TextEncoding::Utf16Be,
    }
}

fn encoding_from_protocol(encoding: TextEncoding) -> FsTextEncoding {
    match encoding {
        TextEncoding::Utf8 => FsTextEncoding::Utf8,
        TextEncoding::Utf8Bom => FsTextEncoding::Utf8Bom,
        TextEncoding::Utf16Le => FsTextEncoding::Utf16Le,
        TextEncoding::Utf16Be => FsTextEncoding::Utf16Be,
    }
}

fn eol_to_protocol(eol: FsLineEnding) -> LineEnding {
    match eol {
        FsLineEnding::Lf => LineEnding::Lf,
        FsLineEnding::Crlf => LineEnding::Crlf,
        FsLineEnding::Cr => LineEnding::Cr,
    }
}

fn eol_from_protocol(eol: LineEnding) -> FsLineEnding {
    match eol {
        LineEnding::Lf => FsLineEnding::Lf,
        LineEnding::Crlf => FsLineEnding::Crlf,
        LineEnding::Cr => FsLineEnding::Cr,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cob_server_protocol::{METHOD_FILES_WRITE, WriteFileParams, decode_file_bytes};

    #[test]
    fn read_bytes_returns_raw_payload_and_metadata() {
        let dir = tempfile::tempdir().unwrap();
        let payload = b"\x00\x01binary\xff\n";
        std::fs::write(dir.path().join("blob.bin"), payload).unwrap();
        let fs = LocalFs::new(dir.path()).unwrap();

        let result = read_bytes("ws-1", &fs, "blob.bin").unwrap();
        assert_eq!(result.workspace_id, "ws-1");
        assert_eq!(result.path, "blob.bin");
        assert_eq!(result.size, payload.len() as u64);
        assert_eq!(decode_file_bytes(&result.data).unwrap(), payload);
        assert_eq!(result.etag, read("ws-1", &fs, "blob.bin").unwrap().etag);

        let missing = read_bytes("ws-1", &fs, "missing.bin").unwrap_err();
        assert_eq!(missing.code, ErrorCode::NotFound);
        let escape = read_bytes("ws-1", &fs, "../outside.bin").unwrap_err();
        assert_eq!(escape.code, ErrorCode::InvalidParams);
    }

    #[test]
    fn read_bytes_rejects_files_over_the_inline_limit() {
        let dir = tempfile::tempdir().unwrap();
        let file = std::fs::File::create(dir.path().join("huge.bin")).unwrap();
        file.set_len(MAX_FILE_BYTES + 1).unwrap();
        drop(file);
        let fs = LocalFs::new(dir.path()).unwrap();
        let error = read_bytes("ws-1", &fs, "huge.bin").unwrap_err();
        assert_eq!(error.code, ErrorCode::TooLarge);
    }

    #[test]
    fn write_preserves_declared_encoding_and_eol() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), b"one\r\ntwo\r\n").unwrap();
        let fs = LocalFs::new(dir.path()).unwrap();
        let read = read("ws-1", &fs, "a.txt").unwrap();
        assert_eq!(read.encoding, TextEncoding::Utf8);
        assert_eq!(read.eol, LineEnding::Crlf);
        assert!(read.text.contains('\n'));

        let _ = METHOD_FILES_WRITE;
        let written = write(
            "ws-1",
            &fs,
            WriteFileParams {
                workspace_id: "ws-1".into(),
                path: "a.txt".into(),
                text: "one\ntwo\nthree\n".into(),
                encoding: Some(read.encoding),
                eol: Some(read.eol),
                expected_etag: Some(read.etag),
                force: false,
                idempotency_key: None,
            },
        )
        .unwrap();
        let bytes = std::fs::read(dir.path().join("a.txt")).unwrap();
        assert_eq!(bytes, b"one\r\ntwo\r\nthree\r\n");
        assert_eq!(written.path, "a.txt");
        assert_eq!(written.line_count, 3);
    }

    #[test]
    fn stale_etag_maps_to_conflict() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), b"old").unwrap();
        let fs = LocalFs::new(dir.path()).unwrap();
        let error = write(
            "ws-1",
            &fs,
            WriteFileParams {
                workspace_id: "ws-1".into(),
                path: "a.txt".into(),
                text: "new".into(),
                encoding: None,
                eol: None,
                expected_etag: Some("stale".into()),
                force: false,
                idempotency_key: None,
            },
        )
        .unwrap_err();
        assert_eq!(error.code, cob_server_protocol::ErrorCode::Conflict);
        assert!(error.retryable);
    }

    #[test]
    fn create_rename_copy_and_delete_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let fs = LocalFs::new(dir.path()).unwrap();
        let created = create(
            "ws-1",
            &fs,
            CreateFileParams {
                workspace_id: "ws-1".into(),
                path: "notes.txt".into(),
                kind: CreateKind::File,
                idempotency_key: None,
            },
        )
        .unwrap();
        assert_eq!(created.kind, FileKind::File);
        let folder = create(
            "ws-1",
            &fs,
            CreateFileParams {
                workspace_id: "ws-1".into(),
                path: "docs".into(),
                kind: CreateKind::Dir,
                idempotency_key: None,
            },
        )
        .unwrap();
        assert_eq!(folder.kind, FileKind::Dir);
        assert_eq!(folder.path, "docs");

        rename(
            &fs,
            TransferFileParams {
                workspace_id: "ws-1".into(),
                from: "notes.txt".into(),
                to: "docs/notes.txt".into(),
                idempotency_key: None,
            },
        )
        .unwrap();
        copy(
            &fs,
            TransferFileParams {
                workspace_id: "ws-1".into(),
                from: "docs/notes.txt".into(),
                to: "docs/copy.txt".into(),
                idempotency_key: None,
            },
        )
        .unwrap();
        let listing = list(
            "ws-1",
            &fs,
            ListFilesParams {
                workspace_id: "ws-1".into(),
                path: "docs".into(),
                show_hidden: false,
            },
        )
        .unwrap();
        assert_eq!(listing.entries.len(), 2);

        // Recursive flag is enforced for directories.
        let error = delete(
            &fs,
            DeleteFileParams {
                workspace_id: "ws-1".into(),
                path: "docs".into(),
                recursive: false,
                trash: false,
                idempotency_key: None,
            },
        )
        .unwrap_err();
        assert_eq!(error.code, cob_server_protocol::ErrorCode::NotEmpty);
        let deleted = delete(
            &fs,
            DeleteFileParams {
                workspace_id: "ws-1".into(),
                path: "docs".into(),
                recursive: true,
                trash: false,
                idempotency_key: None,
            },
        )
        .unwrap();
        assert!(deleted.ok);
        assert!(!deleted.recycled);
        assert!(!dir.path().join("docs").exists());
    }

    #[test]
    fn delete_to_trash_reports_recycled_or_fails_with_entry_intact() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("gone.txt"), b"x").unwrap();
        let fs = LocalFs::new(dir.path()).unwrap();
        let result = delete(
            &fs,
            DeleteFileParams {
                workspace_id: "ws-1".into(),
                path: "gone.txt".into(),
                recursive: false,
                trash: true,
                idempotency_key: None,
            },
        );
        if fs.can_recycle() {
            let result = result.unwrap();
            assert!(result.ok);
            assert!(result.recycled);
            assert!(!dir.path().join("gone.txt").exists());
        } else {
            let error = result.unwrap_err();
            assert_eq!(error.code, ErrorCode::Unsupported);
            assert!(dir.path().join("gone.txt").exists());
        }
    }

    #[test]
    fn delete_to_trash_and_restore_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("restore.txt"), b"keep me\n").unwrap();
        let fs = LocalFs::new(dir.path()).unwrap();
        if !fs.can_recycle() {
            return;
        }
        let deleted = delete(
            &fs,
            DeleteFileParams {
                workspace_id: "ws-1".into(),
                path: "restore.txt".into(),
                recursive: false,
                trash: true,
                idempotency_key: None,
            },
        )
        .unwrap();
        assert!(deleted.ok);
        assert!(deleted.recycled);
        assert!(!dir.path().join("restore.txt").exists());

        let restored = restore_trash(
            &fs,
            RestoreTrashParams {
                workspace_id: "ws-1".into(),
                path: "restore.txt".into(),
            },
        )
        .unwrap();
        assert!(restored.ok);
        assert_eq!(
            std::fs::read(dir.path().join("restore.txt")).unwrap(),
            b"keep me\n"
        );
        let missing = restore_trash(
            &fs,
            RestoreTrashParams {
                workspace_id: "ws-1".into(),
                path: "restore.txt".into(),
            },
        )
        .unwrap_err();
        assert_eq!(missing.code, ErrorCode::NotFound);
    }

    #[test]
    fn restore_trash_missing_path_is_not_found() {
        let dir = tempfile::tempdir().unwrap();
        let fs = LocalFs::new(dir.path()).unwrap();
        let error = restore_trash(
            &fs,
            RestoreTrashParams {
                workspace_id: "ws-1".into(),
                path: "never-trashed.txt".into(),
            },
        )
        .unwrap_err();
        assert_eq!(error.code, ErrorCode::NotFound);
    }

    #[test]
    fn workspace_escape_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let fs = LocalFs::new(dir.path()).unwrap();
        let error = read("ws-1", &fs, "../outside.txt").unwrap_err();
        assert_eq!(error.code, cob_server_protocol::ErrorCode::InvalidParams);
    }
}
