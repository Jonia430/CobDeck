//! Pure state for one open editor buffer: the disk baseline, its etag and the
//! encoding/EOL needed to write it back. The gpui-kit `EditorState` owns the
//! text, selection and undo; this module owns only the facts about the file on
//! disk, so the save, dirty and external-change rules can be tested without a
//! window.

use cob_fs::{FileContent, LineEnding, TextEncoding, WriteResult};

/// The disk state a buffer was last loaded from or written to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenBuffer {
    /// In-memory text as it was on disk (always `\n` line endings).
    pub saved_text: String,
    /// Byte length of `saved_text`, so the common dirty check is O(1) after a
    /// length change.
    saved_len: usize,
    /// Content etag (`mtime-size-sha1[:12]`). `None` only for a buffer that was
    /// never read from disk.
    pub etag: Option<String>,
    pub mtime: u64,
    pub size: u64,
    pub encoding: TextEncoding,
    pub eol: LineEnding,
}

/// What the file on disk looks like relative to the buffer's baseline.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiskVerdict {
    /// Size and mtime still match the baseline.
    Unchanged,
    /// The disk moved while the buffer was clean: reload without asking.
    Reload,
    /// The disk moved while the buffer has unsaved edits: ask before replacing.
    DirtyConflict,
}

impl OpenBuffer {
    pub fn from_content(content: &FileContent) -> Self {
        Self {
            saved_text: content.text.clone(),
            saved_len: content.text.len(),
            etag: (!content.etag.is_empty()).then(|| content.etag.clone()),
            mtime: content.mtime,
            size: content.size,
            encoding: content.encoding,
            eol: content.eol,
        }
    }

    /// Whether `text` differs from the saved baseline. The length check keeps
    /// the common case (an edit changed the byte count) allocation-free; equal
    /// lengths fall through to a character comparison, which is how an undo
    /// back to the saved text becomes clean again.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn is_dirty(&self, text: &str) -> bool {
        self.differs(text.len(), text.chars())
    }

    /// [`Self::is_dirty`] for a borrowed text source such as a `Rope`.
    pub fn differs(&self, byte_len: usize, chars: impl Iterator<Item = char>) -> bool {
        byte_len != self.saved_len || !chars.eq(self.saved_text.chars())
    }

    /// Classify a fresh `stat` against the baseline.
    pub fn disk_verdict(&self, mtime: u64, size: u64, dirty: bool) -> DiskVerdict {
        if mtime == self.mtime && size == self.size {
            DiskVerdict::Unchanged
        } else if dirty {
            DiskVerdict::DirtyConflict
        } else {
            DiskVerdict::Reload
        }
    }

    /// Adopt a successful write: the saved text and the new disk identity.
    pub fn adopt_saved(&mut self, text: &str, written: &WriteResult) {
        self.saved_text.clear();
        self.saved_text.push_str(text);
        self.saved_len = text.len();
        self.etag = (!written.etag.is_empty()).then(|| written.etag.clone());
        self.mtime = written.mtime;
        self.size = written.size;
    }

    /// Adopt a reload: encoding and line ending follow the file on disk.
    pub fn adopt_reloaded(&mut self, content: &FileContent) {
        *self = Self::from_content(content);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;

    fn temp_dir(name: &str) -> PathBuf {
        let path =
            std::env::temp_dir().join(format!("cobdeck-v1-editor-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        path
    }

    fn content(text: &str) -> FileContent {
        FileContent {
            path: "notes.txt".to_string(),
            abs_path: PathBuf::from("notes.txt"),
            root: None,
            text: text.to_string(),
            etag: "etag-1".to_string(),
            mtime: 10,
            size: text.len() as u64,
            language: "text".to_string(),
            binary: false,
            image: false,
            truncated: false,
            line_count: text.lines().count(),
            encoding: TextEncoding::Utf8Bom,
            eol: LineEnding::Crlf,
        }
    }

    #[test]
    fn editing_changes_dirty_and_undoing_back_to_the_saved_text_cleans_it() {
        let buffer = OpenBuffer::from_content(&content("alpha\nbeta\n"));
        assert!(!buffer.is_dirty("alpha\nbeta\n"));
        assert!(buffer.is_dirty("alpha\nbeta\ngamma\n"));
        // Same length, different content: the character comparison decides.
        assert!(buffer.is_dirty("alpha\nbetA\n"));
        assert!(!buffer.differs(11, "alpha\nbeta\n".chars()));
    }

    #[test]
    fn a_save_moves_the_baseline_and_clears_dirty() {
        let mut buffer = OpenBuffer::from_content(&content("one\n"));
        let written = WriteResult {
            etag: "etag-2".to_string(),
            mtime: 20,
            size: 8,
            line_count: 2,
        };
        buffer.adopt_saved("one\ntwo", &written);
        assert!(!buffer.is_dirty("one\ntwo"));
        assert_eq!(buffer.etag.as_deref(), Some("etag-2"));
        assert_eq!(buffer.mtime, 20);
        assert_eq!(buffer.size, 8);
    }

    #[test]
    fn a_reload_takes_the_encoding_and_line_ending_from_disk() {
        let mut buffer = OpenBuffer::from_content(&content("old\n"));
        let mut fresh = content("new\n");
        fresh.encoding = TextEncoding::Utf16Le;
        fresh.eol = LineEnding::Lf;
        fresh.etag = "etag-3".to_string();
        buffer.adopt_reloaded(&fresh);
        assert_eq!(buffer.encoding, TextEncoding::Utf16Le);
        assert_eq!(buffer.eol, LineEnding::Lf);
        assert_eq!(buffer.etag.as_deref(), Some("etag-3"));
        assert!(!buffer.is_dirty("new\n"));
    }

    #[test]
    fn disk_changes_reload_a_clean_buffer_and_ask_a_dirty_one() {
        let buffer = OpenBuffer::from_content(&content("same\n"));
        assert_eq!(buffer.disk_verdict(10, 5, false), DiskVerdict::Unchanged);
        assert_eq!(buffer.disk_verdict(11, 5, false), DiskVerdict::Reload);
        assert_eq!(buffer.disk_verdict(11, 5, true), DiskVerdict::DirtyConflict);
        assert_eq!(
            buffer.disk_verdict(10, 9, true),
            DiskVerdict::DirtyConflict,
            "a size change alone is still a disk change"
        );
    }

    /// The app passes the buffer's encoding and EOL straight to
    /// `write_file_encoded`; this proves that path restores the original BOM,
    /// endianness and line endings rather than silently rewriting as UTF-8/LF.
    #[test]
    fn saving_through_the_buffer_preserves_encoding_and_line_endings() {
        let root = temp_dir("roundtrip");
        let raw: Vec<u8> = [0xFF, 0xFE]
            .into_iter()
            .chain(
                "first\r\nsecond\r\n"
                    .encode_utf16()
                    .flat_map(u16::to_le_bytes),
            )
            .collect();
        fs::write(root.join("wide.txt"), &raw).unwrap();

        let fs_handle = cob_fs::LocalFs::new(&root).unwrap();
        let file = fs_handle.read_file("wide.txt").unwrap();
        let buffer = OpenBuffer::from_content(&file);
        assert_eq!(buffer.encoding, TextEncoding::Utf16Le);
        assert_eq!(buffer.eol, LineEnding::Crlf);

        fs_handle
            .write_file_encoded(
                "wide.txt",
                "first\r\nchanged\n",
                buffer.encoding,
                buffer.eol,
                buffer.etag.as_deref(),
                false,
            )
            .unwrap();
        let written = fs::read(root.join("wide.txt")).unwrap();
        assert_eq!(cob_fs::detect_encoding(&written), TextEncoding::Utf16Le);
        assert_eq!(
            cob_fs::decode_text(&written, TextEncoding::Utf16Le),
            "first\nchanged\n"
        );
        assert!(
            written
                .get(2..)
                .is_some_and(|tail| tail.windows(2).any(|pair| pair == [0x0D, 0x00])),
            "CRLF survives the write as UTF-16LE 0x0D 0x00"
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn saving_a_utf16be_file_keeps_its_endianness() {
        let root = temp_dir("utf16be");
        let raw: Vec<u8> = [0xFE, 0xFF]
            .into_iter()
            .chain("wide\r\nrows".encode_utf16().flat_map(u16::to_be_bytes))
            .collect();
        fs::write(root.join("be.txt"), &raw).unwrap();
        let fs_handle = cob_fs::LocalFs::new(&root).unwrap();
        let file = fs_handle.read_file("be.txt").unwrap();
        let mut buffer = OpenBuffer::from_content(&file);
        assert_eq!(buffer.encoding, TextEncoding::Utf16Be);
        fs_handle
            .write_file_encoded(
                "be.txt",
                "wide\nrows\n",
                buffer.encoding,
                buffer.eol,
                buffer.etag.as_deref(),
                false,
            )
            .unwrap();
        let written = fs::read(root.join("be.txt")).unwrap();
        assert_eq!(&written[..2], &[0xFE, 0xFF]);
        assert_eq!(cob_fs::detect_encoding(&written), TextEncoding::Utf16Be);
        assert_eq!(
            cob_fs::decode_text(&written, TextEncoding::Utf16Be),
            "wide\nrows\n"
        );
        // Re-reading through the app model is clean and keeps the encoding.
        let reread = fs_handle.read_file("be.txt").unwrap();
        buffer.adopt_reloaded(&reread);
        assert_eq!(buffer.encoding, TextEncoding::Utf16Be);
        assert_eq!(buffer.eol, LineEnding::Crlf, "the original CRLF is kept");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn a_stale_etag_is_a_conflict_not_an_overwrite() {
        let root = temp_dir("conflict");
        fs::write(root.join("a.txt"), "old").unwrap();
        let fs_handle = cob_fs::LocalFs::new(&root).unwrap();
        let buffer = OpenBuffer::from_content(&fs_handle.read_file("a.txt").unwrap());
        fs::write(root.join("a.txt"), "changed elsewhere").unwrap();

        let result = fs_handle.write_file_encoded(
            "a.txt",
            "my edit",
            buffer.encoding,
            buffer.eol,
            buffer.etag.as_deref(),
            false,
        );
        assert!(matches!(result, Err(cob_fs::FsError::Conflict { .. })));
        assert_eq!(
            fs::read_to_string(root.join("a.txt")).unwrap(),
            "changed elsewhere"
        );
        let _ = fs::remove_dir_all(root);
    }
}
