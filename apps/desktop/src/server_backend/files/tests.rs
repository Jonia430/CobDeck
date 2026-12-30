use super::super::tests::{WORKSPACE_ID, WORKSPACE_ROOT};

use super::{
    content_from_protocol, encoding_from_protocol, encoding_to_protocol, entry_kind_from_protocol,
    eol_from_protocol, eol_to_protocol, file_bytes_from_protocol, listing_from_protocol,
};
use cob_fs::{EntryKind, FsError, LineEnding as FsLineEnding, TextEncoding as FsTextEncoding};
use cob_server_protocol::{
    FileBytes as ProtocolFileBytes, FileContent as ProtocolFileContent,
    FileEntry as ProtocolFileEntry, FileKind, FileListing, LineEnding as ProtocolLineEnding,
    TextEncoding as ProtocolTextEncoding, encode_file_bytes,
};
use std::path::PathBuf;

#[test]
fn encoding_and_line_ending_round_trip() {
    for encoding in [
        FsTextEncoding::Utf8,
        FsTextEncoding::Utf8Bom,
        FsTextEncoding::Utf16Le,
        FsTextEncoding::Utf16Be,
    ] {
        assert_eq!(
            encoding_from_protocol(encoding_to_protocol(encoding)),
            encoding
        );
    }
    for eol in [FsLineEnding::Lf, FsLineEnding::Crlf, FsLineEnding::Cr] {
        assert_eq!(eol_from_protocol(eol_to_protocol(eol)), eol);
    }
}

#[test]
fn file_kinds_cover_every_protocol_variant() {
    assert_eq!(entry_kind_from_protocol(FileKind::File), EntryKind::File);
    assert_eq!(entry_kind_from_protocol(FileKind::Dir), EntryKind::Dir);
    assert_eq!(
        entry_kind_from_protocol(FileKind::Symlink),
        EntryKind::Symlink
    );
    assert_eq!(entry_kind_from_protocol(FileKind::Other), EntryKind::Other);
}

#[test]
fn listing_conversion_builds_workspace_absolute_paths() {
    let listing = listing_from_protocol(
        WORKSPACE_ROOT,
        FileListing {
            workspace_id: WORKSPACE_ID.into(),
            path: "src".into(),
            entries: vec![
                ProtocolFileEntry {
                    name: "lib.rs".into(),
                    path: "src/lib.rs".into(),
                    kind: FileKind::File,
                    size: Some(12),
                    mtime: Some(34),
                    has_children: false,
                },
                ProtocolFileEntry {
                    name: "nested".into(),
                    path: "src/nested".into(),
                    kind: FileKind::Dir,
                    size: None,
                    mtime: None,
                    has_children: true,
                },
            ],
            truncated: true,
        },
    );
    assert_eq!(listing.path, "src");
    assert_eq!(listing.abs_path, PathBuf::from("/srv/project/src"));
    assert!(listing.truncated);
    assert_eq!(listing.entries.len(), 2);
    assert_eq!(
        listing.entries[0].abs_path,
        PathBuf::from("/srv/project/src/lib.rs")
    );
    assert_eq!(listing.entries[0].kind, EntryKind::File);
    assert_eq!(listing.entries[0].size, Some(12));
    assert_eq!(listing.entries[0].mtime, Some(34));
    assert_eq!(
        listing.entries[1].abs_path,
        PathBuf::from("/srv/project/src/nested")
    );
    assert_eq!(listing.entries[1].kind, EntryKind::Dir);
    assert!(listing.entries[1].has_children);
}

#[test]
fn content_conversion_preserves_metadata_and_clears_local_root() {
    let content = content_from_protocol(
        WORKSPACE_ROOT,
        ProtocolFileContent {
            workspace_id: WORKSPACE_ID.into(),
            path: "src/main.rs".into(),
            etag: "etag-1".into(),
            mtime: 1700,
            size: 14,
            language: "rust".into(),
            binary: false,
            image: false,
            truncated: false,
            line_count: 2,
            encoding: ProtocolTextEncoding::Utf16Be,
            eol: ProtocolLineEnding::Cr,
            text: "fn main() {\r}\r".into(),
        },
    );
    assert_eq!(content.path, "src/main.rs");
    assert_eq!(content.abs_path, PathBuf::from("/srv/project/src/main.rs"));
    assert!(content.root.is_none());
    assert_eq!(content.etag, "etag-1");
    assert_eq!(content.mtime, 1700);
    assert_eq!(content.size, 14);
    assert_eq!(content.language, "rust");
    assert!(!content.binary);
    assert!(!content.image);
    assert!(!content.truncated);
    assert_eq!(content.line_count, 2);
    assert_eq!(content.encoding, FsTextEncoding::Utf16Be);
    assert_eq!(content.eol, FsLineEnding::Cr);
    assert_eq!(content.text, "fn main() {\r}\r");
}

#[test]
fn read_bytes_decodes_base64_and_rejects_invalid_payload() {
    let payload = [0u8, 0xff, b'd', b'a', b't', b'a', b'\n'];
    let raw = file_bytes_from_protocol(ProtocolFileBytes {
        workspace_id: WORKSPACE_ID.into(),
        path: "blob.bin".into(),
        etag: "raw-etag".into(),
        mtime: 42,
        size: payload.len() as u64,
        data: encode_file_bytes(&payload),
    })
    .unwrap();
    assert_eq!(raw.path, "blob.bin");
    assert_eq!(raw.bytes, payload);
    assert_eq!(raw.etag, "raw-etag");
    assert_eq!(raw.mtime, 42);
    assert_eq!(raw.size, payload.len() as u64);

    let invalid = file_bytes_from_protocol(ProtocolFileBytes {
        workspace_id: WORKSPACE_ID.into(),
        path: "bad.bin".into(),
        etag: "bad".into(),
        mtime: 0,
        size: 3,
        data: "not-base64!!".into(),
    });
    match invalid {
        Err(FsError::Io(message)) => assert!(message.contains("base64")),
        other => panic!("expected Io error, got {other:?}"),
    }
}
