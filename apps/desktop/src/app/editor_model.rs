//! Editor tab, diff-view and quick-diff models.
//!
//! These types used to live in `app.rs`; the shell only wires them. They stay
//! child-module items so `app/editor.rs` and the shell share one definition.

use std::sync::atomic::{AtomicU64, Ordering};

use super::*;

/// Monotonic id for every `DiffView`. A reload replaces the whole view behind a
/// new `Rc`, whose address the allocator may reuse; caches keyed on the view
/// must key on this id instead.
static NEXT_DIFF_VIEW_ID: AtomicU64 = AtomicU64::new(1);

/// Open side-by-side diff tab state. Shared behind an `Rc<RefCell<_>>` so the
/// row callbacks can reopen it and a rebuilt view replaces it wholesale.
pub(super) struct DiffView {
    /// Identity of this view instance (see [`NEXT_DIFF_VIEW_ID`]).
    pub(super) id: u64,
    pub(super) diff: FileDiff,
    /// Original path for renames, used when reloading after a revert.
    pub(super) orig_path: Option<String>,
    pub(super) remote: Option<RemoteGit>,
    /// Repository root this diff belongs to, so a status refresh for another
    /// workspace cannot close an unrelated tab.
    pub(super) repo_root: PathBuf,
    /// Indices of contiguous unchanged regions the user collapsed. Empty means
    /// the full file is visible.
    pub(super) collapsed_gaps: HashSet<usize>,
    /// Bumped whenever `diff` or `collapsed_gaps` changes. The flattened row
    /// list is cached against it, because walking every diff row on every
    /// frame was O(file size) per repaint.
    pub(super) rows_revision: u64,
    pub(super) current_hunk: Option<usize>,
    pub(super) error: Option<String>,
    pub(super) busy: bool,
    /// Working-tree text the current rows were computed from. Edits update the
    /// rows only after the autosave debounce.
    pub(super) working_text: String,
    /// Horizontal offset in pixels shared by both halves, so a long line can
    /// be read without widening the window.
    pub(super) h_scroll: f32,
    /// Longest source line in characters. The side-by-side renderer applies
    /// one shared horizontal offset, so this is the extent for its scrollbar.
    pub(super) max_columns: usize,
    /// The side that last received a pointer press. Keyboard copy/select-all
    /// and text input use this to tell the read-only left side from the
    /// editable right side.
    pub(super) active_side: DiffSide,
    /// The live pointer selection. The right side mirrors this into the
    /// `OpenFile` caret/anchor for editing; the left side uses it directly for
    /// read-only selection and copying.
    pub(super) selection: Option<DiffTextSelection>,
    /// A left-button drag is extending `selection`.
    pub(super) selecting: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum DiffSide {
    Old,
    New,
}

/// One find match in a side-by-side diff. A diff is addressed by side and line
/// rather than a byte offset into one buffer, so the matches carry both.
#[derive(Clone, Debug)]
pub(super) struct DiffFindMatch {
    pub(super) side: DiffSide,
    /// Zero-based line in `FileDiff::old_lines` / `new_lines`.
    pub(super) line: usize,
    /// Byte range inside that line.
    pub(super) range: Range<usize>,
    /// Index into `FileDiff::rows`, for scrolling to the match.
    pub(super) row_index: usize,
}

/// What a diff find scan was computed for. The view pointer changes whenever
/// `load_diff` replaces the whole `DiffView`; `rows_revision` changes when a
/// gap is expanded or collapsed.
#[derive(Clone, PartialEq)]
pub(super) struct DiffFindSignature {
    pub(super) path: String,
    pub(super) view: u64,
    pub(super) rows_revision: u64,
    pub(super) query: String,
    pub(super) case_sensitive: bool,
    pub(super) whole_word: bool,
    pub(super) regex: bool,
}

/// A character position in one side of the diff. Lines and columns are
/// zero-based; columns count Unicode scalar values, matching the editor's
/// caret model.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct DiffTextPosition {
    pub(super) line: usize,
    pub(super) column: usize,
}

impl DiffTextPosition {
    pub(super) fn new(line: usize, column: usize) -> Self {
        Self { line, column }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct DiffTextSelection {
    pub(super) side: DiffSide,
    pub(super) anchor: DiffTextPosition,
    pub(super) focus: DiffTextPosition,
}

impl DiffTextSelection {
    pub(super) fn new(side: DiffSide, anchor: DiffTextPosition, focus: DiffTextPosition) -> Self {
        Self {
            side,
            anchor,
            focus,
        }
    }

    /// Source-order endpoints, regardless of drag direction.
    pub(super) fn normalized(self) -> (DiffTextPosition, DiffTextPosition) {
        if (self.anchor.line, self.anchor.column) <= (self.focus.line, self.focus.column) {
            (self.anchor, self.focus)
        } else {
            (self.focus, self.anchor)
        }
    }

    pub(super) fn is_empty(self) -> bool {
        self.anchor == self.focus
    }
}

/// Flattened rows of the diff being painted, keyed by the view and its
/// `rows_revision`.
///
/// The view itself is kept so a freshly allocated `Rc` can never be mistaken
/// for the cached one; closing the diff tab drops the whole entry.
pub(super) type DiffRowsCache =
    RefCell<Option<(Rc<RefCell<DiffView>>, u64, Rc<Vec<editor::DiffListRow>>)>>;

/// The last hunk revert in a diff tab, kept so it can be undone. A revert
/// reloads the diff and replaces its `DiffView`, so this record cannot live
/// inside the view; it is matched by path and side instead.
pub(super) struct DiffRevertUndo {
    pub(super) path: String,
    pub(super) staged: bool,
    /// Forward patch for the reverted hunk: applying it restores the change.
    pub(super) patch: String,
    /// Remote repository when the revert ran over SSH.
    pub(super) remote: Option<RemoteGit>,
}

impl DiffRevertUndo {
    pub(super) fn matches(&self, path: &str, staged: bool) -> bool {
        self.path == path && self.staged == staged
    }
}

/// Editable working-tree side of an unstaged diff.
pub(super) struct DiffWorkingFile {
    pub(super) text: String,
    pub(super) save_path: String,
    pub(super) abs_path: PathBuf,
    pub(super) etag: String,
    pub(super) mtime: u64,
    pub(super) size: u64,
    /// The file's real encoding and line ending. A diff tab saves back into
    /// the working tree, so it must not rewrite the whole file as UTF-8/LF.
    pub(super) encoding: TextEncoding,
    pub(super) eol: LineEnding,
    pub(super) remote: Option<RemoteFs>,
}

/// An on-disk change that arrived while the buffer was dirty. The user decides
/// whether to reload, keep the buffer, or compare.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum QuickDiffKind {
    Added,
    Modified,
    Deleted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct QuickDiffMark {
    pub(super) line: usize,
    pub(super) kind: QuickDiffKind,
}

/// Which virtualized editor list owns the active overview-scrollbar drag.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum EditorScrollbarTarget {
    Editor,
    Diff,
}

/// Axis of the active overview-scrollbar drag.
pub(super) use crate::ui::scrollbar::ScrollbarAxis as EditorScrollbarAxis;

/// Pointer offset inside the scrollbar thumb while it is being dragged.
#[derive(Clone, Copy, Debug)]
pub(super) struct EditorScrollbarDrag {
    pub(super) target: EditorScrollbarTarget,
    pub(super) axis: EditorScrollbarAxis,
    pub(super) grab: f32,
}

/// The index copy of a file, kept for the editor's quick-diff gutter.
///
/// VS Code's quick diff compares the live document against the index copy
/// instead of running `git diff`, so one fetch serves every edit until the
/// index itself changes.
#[derive(Clone, Debug)]
pub(super) struct QuickDiffBaseline {
    pub(super) path: String,
    /// `git_status_revision` the baseline was read at.
    pub(super) status_revision: u64,
    /// `None` when the file is not in the index (untracked), binary, or too
    /// large to diff; the gutter shows no marks then.
    pub(super) text: Option<Rc<str>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ExternalChange {
    pub(super) mtime: u64,
    pub(super) size: u64,
    pub(super) deleted: bool,
}

#[derive(Clone)]
pub(super) struct OpenFile {
    /// Stable identity for this tab. A remote save completes after the tab may
    /// have been closed or the same path reopened, so results are matched by
    /// id instead of by path.
    pub(super) id: u64,
    pub(super) path: String,
    pub(super) abs_path: PathBuf,
    pub(super) text: String,
    pub(super) original: String,
    /// `text != original`, maintained by [`Self::touch`] and
    /// [`Self::set_original`].
    ///
    /// The tab bar, the close guards and the hot-exit backup all ask for this
    /// on every frame, so it is a flag instead of a full-buffer compare. Every
    /// path that edits `text` must go through [`Self::touch`], which is the only
    /// place that bumps `version` and refreshes this flag together — both the
    /// find/Quick Diff/Markdown caches and the editor line index key on
    /// `version`.
    pub(super) dirty: bool,
    /// Dominant line ending of the file. The in-memory buffer always uses
    /// `\n`; this is applied when saving.
    pub(super) eol: LineEnding,
    pub(super) encoding: TextEncoding,
    pub(super) etag: String,
    pub(super) mtime: u64,
    pub(super) size: u64,
    pub(super) language: String,
    pub(super) binary: bool,
    pub(super) image: bool,
    /// Why the image viewer must not decode this tab (`image_info`). `None`
    /// means previews are allowed.
    pub(super) image_limit: Option<image_info::ImageLimit>,
    pub(super) truncated: bool,
    pub(super) read_only: bool,
    pub(super) cursor: usize,
    /// Byte offset where the current selection started. `None` means only a
    /// caret is active; the selection is `min(anchor, cursor)..max(anchor, cursor)`.
    pub(super) selection_anchor: Option<usize>,
    pub(super) error: Option<String>,
    pub(super) conflict: Option<ConflictState>,
    pub(super) remote: Option<RemoteFs>,
    pub(super) undo: Vec<(String, usize)>,
    pub(super) redo: Vec<(String, usize)>,
    /// Bumped on every buffer mutation so the find bar knows its cached matches
    /// are stale.
    pub(super) version: u64,
    /// Byte offset of the first character of every folded line. View state,
    /// never persisted: the ranges are derived from the buffer by
    /// [`super::editor::fold`], and this set only records which of them the
    /// user collapsed. Offsets (not line numbers) survive insertions above a
    /// fold without re-indexing the buffer.
    pub(super) folded: HashSet<usize>,
    /// Bumped when `folded` changes. The display-row cache keys on it, so a
    /// toggle repaints without rebuilding the foldable ranges.
    pub(super) fold_revision: u64,
    /// Markdown tabs can be shown as rendered prose instead of plain text.
    pub(super) preview: bool,
    /// A preview tab is replaced by the next single-click open and pinned on
    /// double-click or when it becomes dirty.
    pub(super) tab_preview: bool,
    /// A clean file changed outside the editor. `None` means no conflict.
    pub(super) external_change: Option<ExternalChange>,
    /// The file no longer exists on disk.
    pub(super) orphan: bool,
    /// Image files only. `None` means "fit the image to the viewer", `Some`
    /// keeps an absolute scale (1.0 = one image pixel per logical pixel) while
    /// the window is resized. Kept per tab so switching files does not reset
    /// an inspection zoom.
    pub(super) image_zoom: Option<f32>,
    /// Pan offset of the image centre from the viewer centre, in logical px.
    pub(super) image_pan: Point<Pixels>,
    /// Side-by-side Git diff. Present only for changed-file tabs, never for
    /// regular files or the read-only unified commit view.
    pub(super) diff: Option<Rc<RefCell<DiffView>>>,
    /// Workspace-relative path used when saving a diff tab's editable right
    /// side. `OpenFile::path` is a diff label, not a filesystem path.
    pub(super) save_path: Option<String>,
    /// A remote save is in flight; the new bytes are not on the server yet.
    pub(super) saving: bool,
    /// The user asked to close the tab while `saving`; the tab closes once the
    /// write lands, and stays open (with the buffer intact) if it fails.
    pub(super) close_after_save: bool,
}

/// Identity source for new editor tabs.
static NEXT_OPEN_FILE_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

pub(super) fn next_open_file_id() -> u64 {
    NEXT_OPEN_FILE_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

pub(super) fn diff_max_columns(diff: &FileDiff) -> usize {
    diff.old_lines
        .iter()
        .chain(&diff.new_lines)
        .map(|line| line.chars().count())
        .max()
        .unwrap_or(0)
}

/// Display label for an editor tab. Diff tabs carry a generated path prefix,
/// so only the file name and a diff marker are shown.
pub(super) fn editor_tab_label(file: &OpenFile) -> String {
    if let Some(rest) = file.path.strip_prefix("compare: ") {
        let (left, right) = rest.split_once(" ↔ ").unwrap_or((rest, ""));
        format!(
            "{} ↔ {} | compare",
            left.rsplit(['/', '\\']).next().unwrap_or(left),
            right.rsplit(['/', '\\']).next().unwrap_or(right)
        )
    } else if let Some(rest) = file.path.strip_prefix("diff (staged): ") {
        format!(
            "{} · staged diff",
            rest.rsplit(['/', '\\']).next().unwrap_or(rest)
        )
    } else if let Some(rest) = file.path.strip_prefix("diff: ") {
        format!("{} · diff", rest.rsplit(['/', '\\']).next().unwrap_or(rest))
    } else {
        file.path
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(&file.path)
            .to_string()
    }
}

impl OpenFile {
    /// Ordered selection range, or `None` when only a caret is active.
    pub(super) fn selection_range(&self) -> Option<Range<usize>> {
        let anchor = self.selection_anchor?;
        let start = anchor.min(self.cursor);
        let end = anchor.max(self.cursor);
        (start < end).then_some(start..end)
    }

    pub(super) fn from_content(content: FileContent) -> Self {
        let image = content.image;
        let image_limit = if image {
            image_info::limit_for_content(&content)
        } else {
            None
        };
        let abs_path = content.abs_path.clone();
        Self::from_parts(content, abs_path, image, image_limit, None)
    }

    /// Open a file read through [`crate::fs_service::FilesService`].
    ///
    /// A remote image has no readable local path, so its bytes are written to
    /// the temp cache first; a local image uses the file `read_file` already
    /// pointed at.
    pub(super) fn from_service(
        file: crate::fs_service::ServiceFile,
        remote: Option<RemoteFs>,
    ) -> Self {
        let crate::fs_service::ServiceFile {
            content,
            remote_bytes,
        } = file;
        let mut abs_path = content.abs_path.clone();
        let mut image = content.image;
        let mut image_limit = None;
        if image {
            match (remote.as_ref(), remote_bytes.as_deref()) {
                (Some(_), Some(bytes)) if !bytes.is_empty() => {
                    use std::hash::{Hash, Hasher};
                    let mut hasher = std::collections::hash_map::DefaultHasher::new();
                    content.path.hash(&mut hasher);
                    content.size.hash(&mut hasher);
                    let extension = std::path::Path::new(&content.path)
                        .extension()
                        .and_then(|extension| extension.to_str())
                        .filter(|extension| extension.chars().all(|ch| ch.is_ascii_alphanumeric()))
                        .unwrap_or("img");
                    let cache = crate::image_cache::dir();
                    let _ = std::fs::create_dir_all(&cache);
                    let cached = cache.join(format!("{}.{extension}", hasher.finish()));
                    if std::fs::write(&cached, bytes).is_ok() {
                        abs_path = cached;
                        image_limit = image_info::limit_for_bytes(bytes);
                    } else {
                        image = false;
                    }
                }
                _ => image_limit = image_info::limit_for_content(&content),
            }
        }
        Self::from_parts(content, abs_path, image, image_limit, remote)
    }

    fn from_parts(
        content: FileContent,
        abs_path: PathBuf,
        image: bool,
        image_limit: Option<image_info::ImageLimit>,
        remote: Option<RemoteFs>,
    ) -> Self {
        Self {
            id: next_open_file_id(),
            path: content.path,
            abs_path,
            original: content.text.clone(),
            text: content.text,
            // A freshly read buffer is exactly what is on disk.
            dirty: false,
            eol: content.eol,
            encoding: content.encoding,
            etag: content.etag,
            mtime: content.mtime,
            size: content.size,
            language: content.language,
            binary: content.binary,
            image,
            image_limit,
            truncated: content.truncated,
            // The buffer only holds the first chunk of a truncated file;
            // saving it back would delete the rest of the file.
            read_only: content.truncated,
            cursor: 0,
            selection_anchor: None,
            error: None,
            conflict: None,
            remote,
            undo: Vec::new(),
            redo: Vec::new(),
            version: 0,
            folded: HashSet::new(),
            fold_revision: 0,
            preview: false,
            tab_preview: false,
            external_change: None,
            orphan: false,
            image_zoom: None,
            image_pan: Point::default(),
            diff: None,
            save_path: None,
            saving: false,
            close_after_save: false,
        }
    }

    pub(super) fn from_diff(path: &str, diff: cob_git::GitDiff) -> Self {
        Self {
            id: next_open_file_id(),
            path: if diff.staged {
                format!("diff (staged): {path}")
            } else {
                format!("diff: {path}")
            },
            abs_path: PathBuf::new(),
            original: diff.text.clone(),
            text: diff.text,
            dirty: false,
            eol: LineEnding::Lf,
            encoding: TextEncoding::Utf8,
            etag: String::new(),
            mtime: 0,
            size: 0,
            language: "diff".to_string(),
            binary: false,
            image: false,
            image_limit: None,
            truncated: diff.truncated,
            read_only: true,
            cursor: 0,
            selection_anchor: None,
            error: None,
            conflict: None,
            remote: None,
            undo: Vec::new(),
            redo: Vec::new(),
            version: 0,
            folded: HashSet::new(),
            fold_revision: 0,
            preview: false,
            tab_preview: false,
            external_change: None,
            orphan: false,
            image_zoom: None,
            image_pan: Point::default(),
            diff: None,
            save_path: None,
            saving: false,
            close_after_save: false,
        }
    }

    pub(super) fn from_file_diff(
        diff: FileDiff,
        orig_path: Option<String>,
        remote: Option<RemoteGit>,
        repo_root: PathBuf,
        working: Option<DiffWorkingFile>,
    ) -> Self {
        let max_columns = diff_max_columns(&diff);
        let path = if diff.is_comparison {
            format!("compare: {} ↔ {}", diff.old_path, diff.path)
        } else if diff.staged {
            format!("diff (staged): {}", diff.path)
        } else {
            format!("diff: {}", diff.path)
        };
        let editable = working.is_some();
        let current_hunk = (!diff.hunks.is_empty()).then_some(0);
        let (
            text,
            original,
            remote_fs,
            save_path,
            abs_path,
            etag,
            mtime,
            size,
            working_text,
            encoding,
            eol,
        ) = match working {
            Some(working) => {
                let size = working.size.max(working.text.len() as u64);
                let working_text = working.text.clone();
                let original = working.text.clone();
                (
                    working.text,
                    original,
                    working.remote,
                    Some(working.save_path),
                    working.abs_path,
                    working.etag,
                    working.mtime,
                    size,
                    working_text,
                    working.encoding,
                    working.eol,
                )
            }
            None => (
                String::new(),
                String::new(),
                None,
                None,
                PathBuf::new(),
                String::new(),
                0,
                0,
                String::new(),
                TextEncoding::Utf8,
                LineEnding::Lf,
            ),
        };
        Self {
            id: next_open_file_id(),
            path,
            abs_path,
            original,
            text,
            // The diff's editable side starts equal to the working-tree text it
            // was reconstructed from.
            dirty: false,
            eol,
            encoding,
            etag,
            mtime,
            size,
            language: "diff".to_string(),
            binary: !editable && diff.binary,
            image: false,
            image_limit: None,
            truncated: diff.truncated,
            read_only: !editable,
            cursor: 0,
            selection_anchor: None,
            error: None,
            conflict: None,
            remote: remote_fs,
            undo: Vec::new(),
            redo: Vec::new(),
            version: 0,
            folded: HashSet::new(),
            fold_revision: 0,
            preview: false,
            tab_preview: false,
            external_change: None,
            orphan: false,
            image_zoom: None,
            image_pan: Point::default(),
            diff: Some(Rc::new(RefCell::new(DiffView {
                id: NEXT_DIFF_VIEW_ID.fetch_add(1, Ordering::Relaxed),
                diff,
                orig_path,
                remote,
                repo_root,
                collapsed_gaps: HashSet::new(),
                rows_revision: 0,
                current_hunk,
                error: None,
                busy: false,
                working_text,
                h_scroll: 0.0,
                max_columns,
                active_side: DiffSide::New,
                selection: None,
                selecting: false,
            }))),
            save_path,
            saving: false,
            close_after_save: false,
        }
    }

    /// Record a buffer mutation: next content revision, refreshed dirty flag.
    ///
    /// This is the single owner of `version` and `dirty`. `version` is what the
    /// find cache (`find.rs`), the Quick Diff marks (`scm.rs`), the Markdown
    /// parse cache and [`super::editor::EditorLineIndex`] key on, so a mutation
    /// that bumps the flag but not the revision (or the other way round) makes
    /// one of them paint stale data — or, for the line index, slice the wrong
    /// buffer.
    pub(super) fn touch(&mut self) {
        self.version = self.version.wrapping_add(1);
        self.dirty = self.text_differs_from_original();
    }

    /// Record that the saved text changed (a write landed) and refresh `dirty`.
    ///
    /// `text` is untouched, so `version` stays: the buffer it describes did not
    /// change. A save that raced with typing leaves the tab dirty, which is
    /// what the old per-frame compare also reported.
    pub(super) fn set_original(&mut self, original: String) {
        self.original = original;
        self.dirty = self.text_differs_from_original();
    }

    /// Replace the whole buffer with what is now on disk, keeping it clean.
    pub(super) fn reload_text(&mut self, text: String) {
        self.original = text.clone();
        self.text = text;
        // The old offsets describe a buffer that no longer exists.
        self.clear_folds();
        self.touch();
    }

    /// Restore a hot-exit buffer: the edited text and the on-disk text differ,
    /// so the tab comes back dirty (and with a fresh revision, so a line index
    /// cached for the previous buffer of this path cannot be reused).
    pub(super) fn restore_buffer(&mut self, text: String, original: String) {
        self.text = text;
        self.original = original;
        self.clear_folds();
        self.touch();
    }

    /// Shift folded line offsets after replacing `start..end` with `inserted`
    /// bytes. Callers run this **before** mutating `text`; the offsets describe
    /// the old buffer.
    pub(super) fn adjust_folds_for_edit(
        &mut self,
        start: usize,
        end: usize,
        inserted_len: usize,
        inserted_newlines: usize,
    ) {
        if super::editor::fold::adjust_offsets(
            &mut self.folded,
            start,
            end,
            inserted_len,
            inserted_newlines,
        ) {
            self.fold_revision = self.fold_revision.wrapping_add(1);
        }
    }

    /// Adjust folds for a whole-buffer replacement (undo, redo). The common
    /// prefix and suffix localise the change, so folds outside it survive.
    pub(super) fn shift_folds_for_whole_text(&mut self, new_text: &str) {
        if self.folded.is_empty() {
            return;
        }
        let old = self.text.as_bytes();
        let new = new_text.as_bytes();
        let max = old.len().min(new.len());
        let mut prefix = 0;
        while prefix < max && old[prefix] == new[prefix] {
            prefix += 1;
        }
        let mut suffix = 0;
        while suffix < max - prefix && old[old.len() - 1 - suffix] == new[new.len() - 1 - suffix] {
            suffix += 1;
        }
        let end = old.len() - suffix;
        let inserted_len = new.len() - suffix - prefix;
        let inserted_newlines = new[prefix..new.len() - suffix]
            .iter()
            .filter(|byte| **byte == b'\n')
            .count();
        self.adjust_folds_for_edit(prefix, end, inserted_len, inserted_newlines);
    }

    pub(super) fn clear_folds(&mut self) {
        if !self.folded.is_empty() {
            self.folded.clear();
            self.fold_revision = self.fold_revision.wrapping_add(1);
        }
    }

    /// Take the next revision of the tab this buffer replaces.
    ///
    /// A freshly built `OpenFile` starts at version 0, which the line-index
    /// cache would read as "the same buffer as before" when the path matches.
    pub(super) fn adopt_revision_of(&mut self, previous: u64) {
        self.version = previous.wrapping_add(1);
        self.dirty = self.text_differs_from_original();
    }

    /// Compare the buffer with the saved text.
    ///
    /// A different length settles it; only a same-length replacement (or an undo
    /// back to the saved text) pays for the compare. Called on mutations, never
    /// per frame.
    fn text_differs_from_original(&self) -> bool {
        self.text.len() != self.original.len() || self.text != self.original
    }

    pub(super) fn dirty(&self) -> bool {
        // The flag is what the tab bar reads on every frame; the exact compare
        // moved to the mutation entry points. Tests still cross-check it there,
        // which is where a missed `touch` would show up.
        #[cfg(test)]
        debug_assert_eq!(
            self.dirty,
            self.text_differs_from_original(),
            "dirty flag out of sync with the buffer: every mutation must go \
             through OpenFile::touch"
        );
        self.dirty
    }

    pub(super) fn cursor_line_column(&self) -> (usize, usize) {
        let clamped = editor_floor_char_boundary(&self.text, self.cursor);
        let before = &self.text[..clamped];
        let line = before.matches('\n').count();
        let column = before
            .rsplit('\n')
            .next()
            .map(str::chars)
            .map(Iterator::count)
            .unwrap_or(0);
        (line, column)
    }
}

/// Which editor tabs a close action removes, relative to the tab it was
/// invoked from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum EditorCloseScope {
    This,
    Others,
    Right,
    Left,
    /// Every tab without unsaved changes.
    Saved,
    All,
}

/// Reconstruct the working-tree text represented by a diff. The editor works
/// on LF text just like the normal file editor does.
pub(super) fn diff_working_text(diff: &FileDiff) -> String {
    let mut text = diff.new_lines.join("\n");
    if diff.new_ends_with_newline {
        text.push('\n');
    }
    text
}

pub(super) fn local_diff_working(diff: &FileDiff, fs: &LocalFs) -> Option<DiffWorkingFile> {
    if diff.staged || !diff.new_exists || diff.binary || diff.truncated {
        return None;
    }
    let text = diff_working_text(diff);
    let content = fs.read_file(&diff.path).ok()?;
    let size = content.size.max(text.len() as u64);
    Some(DiffWorkingFile {
        text,
        save_path: diff.path.clone(),
        abs_path: fs.root().join(&diff.path),
        etag: content.etag,
        mtime: content.mtime,
        size,
        encoding: content.encoding,
        eol: content.eol,
        remote: None,
    })
}

/// What the diff loader learned about the remote file while reading it, so a
/// save can use the same encoding, line ending and precondition the editor
/// would.
pub(super) struct RemoteWorkingMeta {
    pub(super) encoding: TextEncoding,
    pub(super) eol: LineEnding,
    pub(super) etag: String,
    pub(super) mtime: u64,
    pub(super) size: u64,
}

pub(super) fn remote_diff_working(
    diff: &FileDiff,
    fs: &RemoteFs,
    meta: RemoteWorkingMeta,
) -> Option<DiffWorkingFile> {
    if diff.staged || !diff.new_exists || diff.binary || diff.truncated {
        return None;
    }
    let text = diff_working_text(diff);
    let size = meta.size.max(text.len() as u64);
    Some(DiffWorkingFile {
        text,
        save_path: diff.path.clone(),
        abs_path: PathBuf::new(),
        etag: meta.etag,
        mtime: meta.mtime,
        size,
        encoding: meta.encoding,
        eol: meta.eol,
        remote: Some(fs.clone()),
    })
}

/// Path an editor tab writes to. A diff tab's `path` is a display label
/// ("diff: …"); the real file lives in `save_path`.
pub(super) fn editor_file_path(editor: &OpenFile) -> &str {
    editor.save_path.as_deref().unwrap_or(&editor.path)
}

/// Rebuild a diff tab's display label after its file path changed.
pub(super) fn diff_tab_label(path: &str, staged: bool) -> String {
    if staged {
        format!("diff (staged): {path}")
    } else {
        format!("diff: {path}")
    }
}
