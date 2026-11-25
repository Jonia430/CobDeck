//! SEARCH view: content/name search, replace and the dock panel.
//!
//! Child module of `app`. Methods were moved out of `app.rs` mechanically and
//! still take `CobDeckApp`; they share the state defined in the parent module.

use super::*;

use cob_search::plan::SearchMode;

use crate::fs_service::{ReplaceLocation, ReplaceMessages, ReplacementRestore, SearchRequest};

/// Width of the control column at the right of the query and replace rows.
/// Both rows reserve the same space, so the two inputs share one width and
/// line up exactly (VS Code's search layout does the same).
const SEARCH_CONTROLS_WIDTH: f32 = 86.0;

/// Result bound for the flat FILES quick-search list. The SEARCH panel is
/// virtualized and keeps the configured `search.max_results` instead, matching
/// the remote grep path.
const QUICK_SEARCH_LIMIT: usize = 100;

/// Local results the current view may return: the quick list is bounded, the
/// SEARCH panel is not.
fn local_search_limit(in_search_view: bool, configured: usize) -> usize {
    if in_search_view {
        configured
    } else {
        configured.min(QUICK_SEARCH_LIMIT)
    }
}

/// One row of the flattened SEARCH result tree. Group headers, hits and
/// context lines all use the same 22px height, so `uniform_list` can render
/// only the visible slice.
#[derive(Clone, Copy)]
pub(super) enum SearchListRow {
    Group { group: usize },
    File { index: usize },
    Content { index: usize },
    ContextBefore { index: usize, offset: usize },
    ContextAfter { index: usize, offset: usize },
}

/// One file group of the SEARCH panel: the file, the element id of its header
/// row and the indices of its hits in the result list.
///
/// The path and its id are built with the row model. A repaint used to format
/// `search-group-{path}` and clone the path for the header's click handler on
/// every visible group row, which re-hashed a long path every frame.
pub(super) struct SearchGroup {
    pub path: SharedString,
    pub id: SharedString,
    pub hits: Vec<usize>,
}

/// Display strings of one result, built with the row model.
///
/// A hit's id and label used to be rebuilt for every visible row on every
/// frame. The preview and context text deliberately stay in `results`: they are
/// the row's content, so caching them here would duplicate the whole result set
/// instead of a small per-row label.
pub(super) struct SearchHitText {
    /// `search-hit-{index}`, the id of the hit's own row.
    pub id: SharedString,
    /// `▤ name` for a file hit, the line number for a content hit.
    pub label: SharedString,
}

/// Group hits by file in the order the search produced them.
///
/// A `find` over the groups for every hit made this O(hits × files) per
/// frame; the index keeps it linear.
fn group_search_hits(results: &[FileSearchHit]) -> (usize, Vec<SearchGroup>) {
    let mut groups: Vec<SearchGroup> = Vec::new();
    let mut index_of: HashMap<String, usize> = HashMap::new();
    let mut content_hits = 0usize;
    for (index, hit) in results.iter().enumerate() {
        if matches!(hit, FileSearchHit::Content { .. }) {
            content_hits += 1;
        }
        let path = hit.path();
        match index_of.get(path) {
            Some(&group) => groups[group].hits.push(index),
            None => {
                index_of.insert(path.to_string(), groups.len());
                groups.push(SearchGroup {
                    path: SharedString::new(path),
                    id: SharedString::new(format!("search-group-{path}")),
                    hits: vec![index],
                });
            }
        }
    }
    (content_hits, groups)
}

/// The per-result display strings of one search.
fn search_hit_texts(results: &[FileSearchHit]) -> Vec<SearchHitText> {
    results
        .iter()
        .enumerate()
        .map(|(index, hit)| SearchHitText {
            id: SharedString::new(format!("search-hit-{index}")),
            label: match hit {
                FileSearchHit::File { name, .. } => SharedString::new(format!("▤ {name}")),
                FileSearchHit::Content { line, .. } => SharedString::new(line.to_string()),
            },
        })
        .collect()
}

fn search_list_rows(
    groups: &[SearchGroup],
    results: &[FileSearchHit],
    collapsed: &HashSet<String>,
) -> Vec<SearchListRow> {
    let mut rows = Vec::new();
    for (group, entry) in groups.iter().enumerate() {
        rows.push(SearchListRow::Group { group });
        if collapsed.contains(entry.path.as_str()) {
            continue;
        }
        for &index in &entry.hits {
            match results.get(index) {
                Some(FileSearchHit::File { .. }) => rows.push(SearchListRow::File { index }),
                Some(FileSearchHit::Content {
                    context_before,
                    context_after,
                    ..
                }) => {
                    for offset in 0..context_before.len() {
                        rows.push(SearchListRow::ContextBefore { index, offset });
                    }
                    rows.push(SearchListRow::Content { index });
                    for offset in 0..context_after.len() {
                        rows.push(SearchListRow::ContextAfter { index, offset });
                    }
                }
                None => {}
            }
        }
    }
    rows
}

impl CobDeckApp {
    /// Build query options from the SEARCH panel. Search-specific includes and
    /// excludes are separate from the Explorer's `exclude`; the Explorer one is
    /// still applied because VS Code inherits `files.exclude` into search.
    pub(super) fn search_options(&self, cx: &Context<Self>) -> SearchOptions {
        let split = |value: String| -> Vec<String> {
            value
                .split(',')
                .map(str::trim)
                .filter(|part| !part.is_empty())
                .map(str::to_string)
                .collect()
        };
        let mut exclude = self.settings.search.exclude.clone();
        exclude.extend(split(self.file_search.exclude.read(cx).value().to_string()));
        let mut include = self.settings.search.include.clone();
        include.extend(split(self.file_search.include.read(cx).value().to_string()));
        SearchOptions {
            hidden: self.tree.explorer.show_hidden(),
            limit: self.file_search.max_results,
            timeout_ms: 4000,
            max_files: 20_000,
            exclude,
            include,
            case_sensitive: self.file_search.case_sensitive,
            regex: self.file_search.regex,
            whole_word: self.file_search.whole_word,
            smart_case: self.file_search.smart_case,
            preserve_case: self.file_search.preserve_case,
            context_lines: self.file_search.context_lines,
            multiline: self.file_search.multiline,
            // `.gitignore` filtering is fixed off: search always walks the
            // ignore rules' contents (the built-in exclude list still skips
            // VCS metadata and dependency directories).
            use_gitignore: false,
            ..SearchOptions::default()
        }
    }

    pub(super) fn adjust_search_context(&mut self, delta: i32, cx: &mut Context<Self>) {
        self.file_search.context_lines =
            (self.file_search.context_lines as i32 + delta).clamp(0, 20) as usize;
        self.settings.search.context_lines = self.file_search.context_lines;
        self.save_settings();
        self.rerun_file_search(cx);
    }

    pub(super) fn cycle_search_max(&mut self, cx: &mut Context<Self>) {
        self.file_search.max_results = match self.file_search.max_results {
            500 => 2_000,
            2_000 => 10_000,
            10_000 => 0,
            _ => 500,
        };
        self.settings.search.max_results = self.file_search.max_results;
        self.save_settings();
        self.rerun_file_search(cx);
    }

    pub(super) fn file_search_context(&self) -> String {
        if let Some(remote) = self.workspace_remote() {
            format!("remote:{}", remote.root())
        } else if let Some(fs) = self.fs.as_ref() {
            format!("local:{}", fs.root().display())
        } else {
            "none".to_string()
        }
    }

    /// Stop the in-flight walk, if any. Called when the query changes or the
    /// panel is cleared; cancelling an already-finished walk is a no-op.
    fn cancel_file_search(&mut self) {
        if let Some(cancel) = self.file_search.cancel.take() {
            cancel.cancel();
        }
    }

    pub(super) fn clear_file_search(&mut self, cx: &mut Context<Self>) {
        self.cancel_file_search();
        self.file_search.generation += 1;
        self.file_search.query.clear();
        self.file_search.signature = None;
        self.file_search.results.clear();
        self.file_search.view_revision += 1;
        self.file_search.index = 0;
        self.file_search.busy = false;
        self.file_search.error = None;
        self.file_search.notice = None;
        self.file_search.truncated = false;
        self.file_search.timed_out = false;
        self.file_search
            .input
            .update(cx, |input, cx| input.clear(cx));
    }

    pub(super) fn sync_file_search(&mut self, cx: &mut Context<Self>) {
        // The SEARCH panel is the only writer of these inputs. While another
        // dock tab is active nothing can change, and this runs in the render
        // prologue of every frame; skip the reads and the comparison entirely.
        if !(self.show_dock && self.dock_tab == DockTab::Search) {
            return;
        }
        let context = self.file_search_context();
        if context != self.file_search.context {
            self.file_search.context = context;
            self.clear_file_search(cx);
            return;
        }
        let options = FileSearchOptionsKey {
            case_sensitive: self.file_search.case_sensitive,
            whole_word: self.file_search.whole_word,
            regex: self.file_search.regex,
            preserve_case: self.file_search.preserve_case,
            smart_case: self.file_search.smart_case,
            multiline: self.file_search.multiline,
            context_lines: self.file_search.context_lines,
            max_results: self.file_search.max_results,
        };
        let (query, include, exclude) = {
            let input = self.file_search.input.read(cx);
            let include_field = self.file_search.include.read(cx);
            let exclude_field = self.file_search.exclude.read(cx);
            let query = input.value().trim();
            let include = include_field.value().trim();
            let exclude = exclude_field.value().trim();
            // `is_some_and` on the last signature keeps this allocation-free;
            // the owned strings below are only built when it changed.
            if self
                .file_search
                .signature
                .as_ref()
                .is_some_and(|signature| {
                    signature.query == query
                        && signature.include == include
                        && signature.exclude == exclude
                        && signature.options == options
                })
            {
                return;
            }
            (query.to_string(), include.to_string(), exclude.to_string())
        };
        // The previous walk is now obsolete; stop it before the debounce even
        // starts a new one.
        self.cancel_file_search();
        self.file_search.signature = Some(FileSearchSignature {
            query: query.clone(),
            include,
            exclude,
            options,
        });
        self.file_search.query = query.clone();
        self.file_search.index = 0;
        self.file_search.results.clear();
        self.file_search.view_revision += 1;
        self.file_search.error = None;
        self.file_search.notice = None;
        self.file_search.truncated = false;
        self.file_search.timed_out = false;
        self.file_search.generation += 1;
        if query.is_empty() {
            self.file_search.busy = false;
            return;
        }
        // Debounce the walk. The signature changes on every keystroke and the
        // traversal cannot be cancelled, so typing "hello" used to start five
        // full-tree searches in parallel, each competing with the UI for a
        // core. Only the last one after a short pause runs.
        self.file_search.busy = true;
        self.search_debounce = self.search_debounce.wrapping_add(1);
        let generation = self.search_debounce;
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(180))
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.search_debounce == generation {
                    this.start_file_search(&query, cx);
                }
            });
        })
        .detach();
    }

    pub(super) fn rerun_file_search(&mut self, cx: &mut Context<Self>) {
        self.file_search.signature = None;
        self.sync_file_search(cx);
        cx.notify();
    }

    /// Run one search through [`crate::fs_service::FilesService`]. Local names
    /// plus content matches and remote `find`/`grep` output arrive in the same
    /// shape, so this panel no longer branches on the backend.
    pub(super) fn start_file_search(&mut self, query: &str, cx: &mut Context<Self>) {
        let Some(service) = self.files_service() else {
            self.file_search.error = Some(self.tr("no workspace", "没有工作区").to_string());
            self.file_search.busy = false;
            return;
        };
        let generation = self.file_search.generation;
        self.file_search.busy = true;
        // The FILES quick search renders a flat list and keeps a small bound;
        // the SEARCH panel shows the configured number of results (it is
        // virtualized).
        let in_search_view = self.show_dock && self.dock_tab == DockTab::Search;
        let mut options = self.search_options(cx);
        // `max_results == 0` means unlimited; the remote grep still needs a
        // concrete `head` bound, and the local walker caps at 20k anyway.
        let configured = if options.limit == 0 {
            20_000
        } else {
            options.limit.min(20_000)
        };
        let limit = local_search_limit(in_search_view, configured);
        options.limit = limit;
        let cancel = cob_fs::Cancellation::new();
        self.file_search.cancel = Some(cancel.clone());
        let request = SearchRequest {
            query: query.to_string(),
            options,
            mode: SearchMode::Matches { limit },
            name_limit: 40,
            name_timeout: Duration::from_millis(700),
            excludes: self.settings.search.exclude.clone(),
            timeout: Duration::from_secs(6),
            cancel,
        };
        let rx = service.search(request);
        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.recv().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                if this.file_search.generation != generation {
                    return;
                }
                match result {
                    Ok(result) => {
                        let mut hits: Vec<FileSearchHit> = result
                            .names
                            .into_iter()
                            .map(|hit| FileSearchHit::File {
                                path: hit.path,
                                name: hit.name,
                            })
                            .collect();
                        hits.extend(result.hits.into_iter().map(|hit| FileSearchHit::Content {
                            path: hit.path,
                            line: hit.line,
                            preview: hit.preview,
                            start: hit.start,
                            end: hit.end,
                            context_before: hit.context_before,
                            context_after: hit.context_after,
                        }));
                        if !in_search_view {
                            hits.truncate(QUICK_SEARCH_LIMIT);
                        }
                        this.apply_file_search_results(
                            generation,
                            hits,
                            result.truncated,
                            result.timed_out,
                            None,
                            cx,
                        );
                    }
                    Err(error) => this.apply_file_search_results(
                        generation,
                        Vec::new(),
                        false,
                        false,
                        Some(error),
                        cx,
                    ),
                }
            });
        })
        .detach();
    }

    pub(super) fn apply_file_search_results(
        &mut self,
        generation: u64,
        results: Vec<FileSearchHit>,
        truncated: bool,
        timed_out: bool,
        error: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if generation != self.file_search.generation {
            return;
        }
        self.file_search.results = results;
        self.file_search.view_revision += 1;
        self.file_search.index = 0;
        self.file_search.busy = false;
        self.file_search.truncated = truncated;
        self.file_search.timed_out = timed_out;
        self.file_search.error = error;
        self.file_search.collapsed_files.clear();
        cx.notify();
    }

    pub(super) fn replace_selected_file_search_hit(&mut self, cx: &mut Context<Self>) {
        let Some(FileSearchHit::Content {
            path,
            line,
            start,
            end,
            ..
        }) = self
            .file_search
            .results
            .get(self.file_search.index)
            .cloned()
        else {
            self.file_search.notice = Some(
                self.tr(
                    "Select a content result to replace.",
                    "请选择一条内容搜索结果。",
                )
                .to_string(),
            );
            cx.notify();
            return;
        };
        let query = self.file_search.input.read(cx).value().trim().to_string();
        if query.is_empty() {
            self.file_search.error = Some(
                self.tr("Enter a query first.", "请先输入搜索内容。")
                    .to_string(),
            );
            cx.notify();
            return;
        }
        let replacement = self.file_search.replace.read(cx).value().to_string();
        let options = self.search_options(cx);
        let Some(service) = self.files_service() else {
            return;
        };
        let remote = service.is_remote();
        // Local results carry exact byte offsets; remote grep reports a line,
        // so the first match on that line is replaced.
        let location = if remote {
            ReplaceLocation::Line(line)
        } else {
            ReplaceLocation::Bytes { start, end }
        };
        let generation = self.file_search.generation;
        let path_for_ui = path.clone();
        let rx = service.replace_one(path, location, query, replacement, options);
        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.recv().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                if this.file_search.generation != generation {
                    return;
                }
                match result {
                    Ok(()) => {
                        this.file_search.error = None;
                        if remote {
                            this.refresh_remote_git(cx);
                        } else {
                            this.reload_open_files(std::slice::from_ref(&path_for_ui));
                            this.refresh_local_inline_parent(&parent_path(&path_for_ui), cx);
                            this.schedule_git_refresh(cx);
                        }
                        this.rerun_file_search(cx);
                        this.file_search.notice = Some(format!(
                            "1 {} · 1 {}",
                            this.tr("replacement", "处替换"),
                            this.tr("file", "个文件")
                        ));
                    }
                    Err(error) => this.file_search.error = Some(error),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn replace_all_file_search(&mut self, cx: &mut Context<Self>) {
        let query = self.file_search.input.read(cx).value().trim().to_string();
        if query.is_empty() {
            self.file_search.error = Some(
                self.tr("Enter a query first.", "请先输入搜索内容。")
                    .to_string(),
            );
            cx.notify();
            return;
        }
        let replacement = self.file_search.replace.read(cx).value().to_string();
        let Some(service) = self.files_service() else {
            return;
        };
        let remote = service.is_remote();
        let mut options = self.search_options(cx);
        options.timeout_ms = 30_000;
        options.max_files = 20_000;
        let generation = self.file_search.generation;
        self.file_search.notice = Some(self.tr("replacing…", "替换中…").to_string());
        let messages = ReplaceMessages {
            timed_out: self
                .tr(
                    "the remote search timed out; some files may be unchanged",
                    "远程搜索超时，部分文件可能未被替换",
                )
                .to_string(),
            truncated: self
                .tr(
                    "the remote file list was truncated; some files may be unchanged",
                    "远程文件列表被截断，部分文件可能未被替换",
                )
                .to_string(),
            too_large: self
                .tr(
                    "file is larger than the 5 MiB text limit; skipped",
                    "文件超过 5 MiB 文本上限，已跳过",
                )
                .to_string(),
        };
        let rx = service.replace_all(query, replacement, options, messages);
        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.recv().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                if generation != this.file_search.generation {
                    return;
                }
                match result {
                    Ok(crate::fs_service::ServiceReplace { outcome, updated }) => {
                        if remote {
                            // Open tabs must follow the replacement, or their
                            // next save would conflict (or write the old text
                            // back).
                            this.reload_open_remote_files(
                                &updated
                                    .into_iter()
                                    .map(|file| (file.path, file.text, file.etag, file.size))
                                    .collect::<Vec<_>>(),
                            );
                        } else {
                            let mut parents = HashSet::new();
                            for path in &outcome.changed_paths {
                                parents.insert(parent_path(path));
                            }
                            this.reload_open_files(&outcome.changed_paths);
                            for parent in parents {
                                this.refresh_local_inline_parent(&parent, cx);
                            }
                        }
                        this.file_search.replace_undo =
                            (!outcome.previous.is_empty()).then_some(ReplaceUndoBatch {
                                remote,
                                entries: outcome
                                    .previous
                                    .iter()
                                    .map(|entry| ReplaceUndoEntry {
                                        path: entry.path.clone(),
                                        text: entry.text.clone(),
                                        encoding: entry.encoding,
                                        eol: entry.eol,
                                    })
                                    .collect(),
                            });
                        if remote {
                            this.refresh_remote_git(cx);
                        } else {
                            this.schedule_git_refresh(cx);
                        }
                        this.rerun_file_search(cx);
                        let mut notice = format!(
                            "{} {} · {} {}",
                            outcome.replacements,
                            this.tr("replacements", "处替换"),
                            outcome.changed_paths.len(),
                            this.tr("files", "个文件")
                        );
                        if !outcome.errors.is_empty() {
                            notice.push_str(&format!(
                                " · {} {}",
                                outcome.errors.len(),
                                this.tr("errors", "个错误")
                            ));
                            if remote {
                                this.file_search.error = Some(outcome.errors.join("\n"));
                            }
                        }
                        this.file_search.notice = Some(notice);
                        cx.notify();
                    }
                    Err(error) => {
                        this.file_search.error = Some(error);
                        this.file_search.notice = None;
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    /// Restore the files touched by the last Replace All. This is a plain
    /// file-operation undo, separate from the editor's text undo stack.
    pub(super) fn undo_search_replace(&mut self, cx: &mut Context<Self>) {
        let Some(batch) = self.file_search.replace_undo.take() else {
            return;
        };
        let Some(service) = self.files_service() else {
            return;
        };
        let generation = self.file_search.generation;
        let remote = batch.remote;
        let paths: Vec<String> = batch
            .entries
            .iter()
            .map(|entry| entry.path.clone())
            .collect();
        let entries = batch
            .entries
            .into_iter()
            .map(|entry| ReplacementRestore {
                path: entry.path,
                text: entry.text,
                encoding: entry.encoding,
                eol: entry.eol,
            })
            .collect();
        let rx = service.restore_replacements(entries);
        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.recv().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                if this.file_search.generation != generation {
                    return;
                }
                match result {
                    Ok(errors) => {
                        this.file_search.error = (!errors.is_empty()).then(|| errors.join("\n"));
                        this.file_search.notice =
                            Some(this.tr("replacements undone", "已撤销替换").to_string());
                        if remote {
                            this.refresh_remote_git(cx);
                        } else {
                            this.reload_open_files(&paths);
                            this.schedule_git_refresh(cx);
                        }
                        this.rerun_file_search(cx);
                    }
                    Err(error) => this.file_search.error = Some(error),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn reload_open_files(&mut self, paths: &[String]) {
        let Some(fs) = self.fs.as_ref() else {
            return;
        };
        let mut reloaded = false;
        for editor in &mut self.editors {
            if editor.dirty() || !paths.iter().any(|path| path == &editor.path) {
                continue;
            }
            if let Ok(content) = fs.read_file(&editor.path) {
                editor::replace_open_file_from_content(editor, content, false);
                reloaded = true;
            }
        }
        if reloaded {
            *self.editor_lines_cache.borrow_mut() = None;
        }
    }

    /// Apply the new remote text to tabs whose file was just rewritten.
    ///
    /// A clean tab follows the replacement. A tab with unsaved edits keeps its
    /// buffer but gets the conflict banner: its etag no longer matches, and
    /// saving it over the replacement has to be an explicit choice.
    fn reload_open_remote_files(&mut self, updated: &[(String, String, String, u64)]) {
        for (path, text, etag, size) in updated {
            let Some(editor) = self
                .editors
                .iter_mut()
                .find(|editor| editor.remote.is_some() && &editor.path == path)
            else {
                continue;
            };
            if editor.dirty() {
                editor.conflict = Some(ConflictState {
                    current_etag: etag.clone(),
                    mtime: 0,
                    size: *size,
                });
                editor.saving = false;
                editor.close_after_save = false;
                continue;
            }
            editor.reload_text(text.clone());
            editor.etag = etag.clone();
            editor.size = *size;
            editor.cursor = editor_floor_char_boundary(&editor.text, editor.cursor);
            editor.selection_anchor = None;
            editor.conflict = None;
            editor.external_change = None;
        }
        *self.editor_lines_cache.borrow_mut() = None;
    }

    /// F4 / Shift+F4: jump to the next or previous content hit and open it.
    pub(super) fn search_next_hit(
        &mut self,
        forward: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let content_indices: Vec<usize> = self
            .file_search
            .results
            .iter()
            .enumerate()
            .filter(|(_, hit)| matches!(hit, FileSearchHit::Content { .. }))
            .map(|(index, _)| index)
            .collect();
        if content_indices.is_empty() {
            return;
        }
        let current_position = content_indices
            .iter()
            .position(|index| *index == self.file_search.index);
        let next_position = match (current_position, forward) {
            (Some(position), true) => (position + 1) % content_indices.len(),
            (Some(position), false) => {
                (position + content_indices.len() - 1) % content_indices.len()
            }
            (None, true) => 0,
            (None, false) => content_indices.len() - 1,
        };
        let index = content_indices[next_position];
        self.file_search.index = index;
        self.open_file_search_hit(index, window, cx);
    }

    pub(super) fn open_file_search_hit(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(hit) = self.file_search.results.get(index).cloned() else {
            return;
        };
        let path = hit.path().to_string();
        self.open_at(&path, hit.line(), window, cx);
        cx.notify();
    }

    /// Keyboard semantics for the SEARCH result list, shared with FILES and
    /// GIT through `kit::row`. Arrows move the active hit, Enter opens it.
    pub(super) fn handle_search_row_key(
        &mut self,
        key: kit::RowKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let count = self.file_search.results.len();
        if count == 0 {
            return;
        }
        let current = (self.file_search.index < count).then_some(self.file_search.index);
        let mut nav = kit::RowNav::new();
        nav.set_cursor(current);
        let Some(transition) = nav.handle(key, count) else {
            return;
        };
        match transition {
            kit::RowTransition::Move(next) => {
                self.file_search.index = next;
                let row = {
                    let cache = self.search_rows_cache.borrow();
                    cache.rows.iter().position(|row| match row {
                        SearchListRow::File { index }
                        | SearchListRow::Content { index }
                        | SearchListRow::ContextBefore { index, .. }
                        | SearchListRow::ContextAfter { index, .. } => *index == next,
                        SearchListRow::Group { .. } => false,
                    })
                };
                if let Some(row) = row {
                    let _ = self.columns.search.update(cx, |search, _| {
                        search.scroll_to_item(row, ScrollStrategy::Center);
                    });
                }
                cx.notify();
            }
            kit::RowTransition::Activate(index) => {
                self.open_file_search_hit(index, window, cx);
            }
            kit::RowTransition::ContextMenu(_) | kit::RowTransition::Toggle(_, _) => {}
        }
    }

    /// The dedicated SEARCH view: options, include/exclude, grouped results
    /// and Replace with a one-step undo.
    pub(super) fn render_search(
        &self,
        scroll: &UniformListScrollHandle,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let toggle = |id: &'static str,
                      label: &'static str,
                      active: bool,
                      action: fn(&mut Self, &mut Window, &mut Context<Self>)| {
            kit::icon_toggle(div().id(id), &self.theme, active)
                .on_click(cx.listener(move |this, _event, window, cx| action(this, window, cx)))
                .child(label)
        };

        // Grouping and flattening are O(results) with per-hit string work, so
        // the model is reused until the hits or the collapsed set change.
        let revision = self.file_search.view_revision;
        let cached = {
            let cache = self.search_rows_cache.borrow();
            (cache.valid && cache.revision == revision).then(|| {
                (
                    cache.content_hits,
                    cache.groups.clone(),
                    cache.rows.clone(),
                    cache.hits.clone(),
                )
            })
        };
        let (content_hits, groups, rows, hits) = match cached {
            Some(cached) => cached,
            None => {
                let (content_hits, groups) = group_search_hits(&self.file_search.results);
                let groups = Rc::new(groups);
                let rows = Rc::new(search_list_rows(
                    &groups,
                    &self.file_search.results,
                    &self.file_search.collapsed_files,
                ));
                let hits = Rc::new(search_hit_texts(&self.file_search.results));
                let mut cache = self.search_rows_cache.borrow_mut();
                cache.revision = revision;
                cache.valid = true;
                cache.content_hits = content_hits;
                cache.groups = groups.clone();
                cache.rows = rows.clone();
                cache.hits = hits.clone();
                (content_hits, groups, rows, hits)
            }
        };
        let row_count = rows.len();
        let groups_for_rows = groups.clone();
        let hits_for_rows = hits.clone();
        let processor = cx.processor(move |this, range: Range<usize>, _window, cx| {
            let mut items = Vec::with_capacity(range.len());
            for index in range {
                if let Some(row) = rows.get(index) {
                    items.push(this.search_result_row(&groups_for_rows, &hits_for_rows, *row, cx));
                }
            }
            items
        });
        let mut summary = if self.file_search.busy {
            self.tr("searching…", "搜索中…").to_string()
        } else {
            format!(
                "{} {} · {} {}",
                content_hits,
                self.tr("results", "个结果"),
                groups.len(),
                self.tr("files", "个文件")
            )
        };
        if self.file_search.timed_out {
            summary.push_str(" · ");
            summary.push_str(self.tr("timed out", "已超时"));
        }
        if self.file_search.truncated {
            summary.push_str(" · ");
            summary.push_str(self.tr("partial results", "结果已截断"));
        }

        div()
            .flex_1()
            .overflow_hidden()
            .flex()
            .flex_col()
            .child(
                div()
                    .px_2()
                    .pt_1()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(
                        kit::text_action(
                            div()
                                .id("search-replace-toggle")
                                .w(px(16.0))
                                .flex_shrink_0(),
                            &self.theme,
                            kit::ActionTone::Muted,
                        )
                        .on_click(cx.listener(|this, _event, window, cx| {
                            this.file_search.replace_open = !this.file_search.replace_open;
                            if this.file_search.replace_open {
                                let focus =
                                    this.file_search.replace.read(cx).focus_handle().clone();
                                window.focus(&focus, cx);
                            }
                            cx.notify();
                        }))
                        .child(if self.file_search.replace_open {
                            "▾"
                        } else {
                            "▸"
                        }),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .child(self.file_search.input.clone()),
                    )
                    .child(
                        div()
                            .w(px(SEARCH_CONTROLS_WIDTH))
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .justify_end()
                            .gap_0p5()
                            .child(toggle(
                                "search-view-case",
                                "Aa",
                                self.file_search.case_sensitive,
                                |this, _window, cx| {
                                    this.file_search.case_sensitive =
                                        !this.file_search.case_sensitive;
                                    this.rerun_file_search(cx);
                                },
                            ))
                            .child(toggle(
                                "search-view-word",
                                "ab",
                                self.file_search.whole_word,
                                |this, _window, cx| {
                                    this.file_search.whole_word = !this.file_search.whole_word;
                                    this.rerun_file_search(cx);
                                },
                            ))
                            .child(toggle(
                                "search-view-regex",
                                ".*",
                                self.file_search.regex,
                                |this, _window, cx| {
                                    this.file_search.regex = !this.file_search.regex;
                                    this.rerun_file_search(cx);
                                },
                            ))
                            .child(toggle(
                                "search-view-options",
                                "⋯",
                                self.file_search.options_open,
                                |this, _window, cx| {
                                    this.file_search.options_open = !this.file_search.options_open;
                                    cx.notify();
                                },
                            )),
                    ),
            )
            .when(self.file_search.replace_open, |this| {
                this.child(
                    div()
                        .px_2()
                        .pt_1()
                        .flex()
                        .items_center()
                        .gap_1()
                        // The chevron column on the query row is mirrored by a
                        // spacer here, so both inputs start and end at the same
                        // x position.
                        .child(div().w(px(16.0)).flex_shrink_0())
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .child(self.file_search.replace.clone()),
                        )
                        .child(
                            div()
                                .w(px(SEARCH_CONTROLS_WIDTH))
                                .flex_shrink_0()
                                .flex()
                                .items_center()
                                .gap_0p5()
                                .child(
                                    kit::button(
                                        div().id("search-view-replace-one"),
                                        &self.theme,
                                        kit::ButtonKind::Secondary,
                                        kit::ButtonSize::Compact,
                                    )
                                    .flex_1()
                                    .h(px(20.0))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .on_click(cx.listener(|this, _event, _window, cx| {
                                        this.replace_selected_file_search_hit(cx);
                                    }))
                                    .child(self.tr("Replace", "替换")),
                                )
                                .child(
                                    kit::button(
                                        div().id("search-view-replace-all"),
                                        &self.theme,
                                        kit::ButtonKind::Primary,
                                        kit::ButtonSize::Compact,
                                    )
                                    .flex_1()
                                    .h(px(20.0))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .on_click(cx.listener(|this, _event, _window, cx| {
                                        this.replace_all_file_search(cx);
                                    }))
                                    .child(self.tr("All", "全部")),
                                ),
                        ),
                )
            })
            .when(self.file_search.options_open, |this| {
                this.child(
                    div()
                        .px_2()
                        .pt_1()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(self.file_search.include.clone())
                        .child(self.file_search.exclude.clone())
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap_2()
                                .child(
                                    kit::text_action(
                                        div().id("search-preserve-case").text_xs().text_color(
                                            rgba(if self.file_search.preserve_case {
                                                self.theme.accent
                                            } else {
                                                self.theme.muted
                                            }),
                                        ),
                                        &self.theme,
                                        kit::ActionTone::Inherit,
                                    )
                                    .on_click(cx.listener(|this, _event, _window, cx| {
                                        this.file_search.preserve_case =
                                            !this.file_search.preserve_case;
                                        cx.notify();
                                    }))
                                    .child(format!(
                                        "AB {}",
                                        self.tr("preserve case", "保留大小写")
                                    )),
                                )
                                .child(
                                    kit::text_action(
                                        div().id("search-multiline").text_xs().text_color(rgba(
                                            if self.file_search.multiline {
                                                self.theme.accent
                                            } else {
                                                self.theme.muted
                                            },
                                        )),
                                        &self.theme,
                                        kit::ActionTone::Inherit,
                                    )
                                    .on_click(cx.listener(|this, _event, _window, cx| {
                                        this.file_search.multiline = !this.file_search.multiline;
                                        this.rerun_file_search(cx);
                                    }))
                                    .child(self.tr("multiline", "多行")),
                                )
                                .child(
                                    kit::row_action(
                                        div().id("search-context-less"),
                                        &self.theme,
                                        kit::ActionTone::Muted,
                                    )
                                    .on_click(cx.listener(|this, _event, _window, cx| {
                                        this.adjust_search_context(-1, cx);
                                    }))
                                    .child("−"),
                                )
                                .child(div().text_xs().text_color(rgba(self.theme.faint)).child(
                                    format!(
                                        "{} {}",
                                        self.tr("context", "上下文"),
                                        self.file_search.context_lines
                                    ),
                                ))
                                .child(
                                    kit::row_action(
                                        div().id("search-context-more"),
                                        &self.theme,
                                        kit::ActionTone::Muted,
                                    )
                                    .on_click(cx.listener(|this, _event, _window, cx| {
                                        this.adjust_search_context(1, cx);
                                    }))
                                    .child("+"),
                                )
                                .child(
                                    kit::row_action(
                                        div().id("search-max"),
                                        &self.theme,
                                        kit::ActionTone::Muted,
                                    )
                                    .on_click(cx.listener(|this, _event, _window, cx| {
                                        this.cycle_search_max(cx);
                                    }))
                                    .child(
                                        if self.file_search.max_results == 0 {
                                            "max ∞".to_string()
                                        } else {
                                            format!("max {}", self.file_search.max_results)
                                        },
                                    ),
                                ),
                        ),
                )
            })
            .when(!self.file_search.query.is_empty(), |this| {
                this.child(
                    div()
                        .px_2()
                        .py_1()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .text_xs()
                                .text_color(rgba(self.theme.dim))
                                .child(summary),
                        )
                        .when(self.file_search.replace_undo.is_some(), |this| {
                            this.child(
                                kit::text_action(
                                    div().id("search-undo-replace").text_xs(),
                                    &self.theme,
                                    kit::ActionTone::Accent,
                                )
                                .on_click(cx.listener(|this, _event, _window, cx| {
                                    this.undo_search_replace(cx);
                                }))
                                .child(self.tr("Undo", "撤销")),
                            )
                        }),
                )
            })
            .when_some(self.file_search.error.clone(), |this, error| {
                this.child(
                    div()
                        .px_2()
                        .pb_1()
                        .text_xs()
                        .text_color(rgba(self.theme.danger))
                        .child(error),
                )
            })
            .when_some(self.file_search.notice.clone(), |this, notice| {
                this.child(
                    div()
                        .px_2()
                        .pb_1()
                        .text_xs()
                        .text_color(rgba(self.theme.info))
                        .child(notice),
                )
            })
            .child(
                div()
                    .id("search-results-scroll")
                    .flex_1()
                    .min_h(px(0.0))
                    .flex()
                    .flex_col()
                    .track_focus(&self.search_focus)
                    .when(
                        !self.file_search.busy
                            && !self.file_search.query.is_empty()
                            && self.file_search.results.is_empty()
                            && self.file_search.error.is_none(),
                        |this| {
                            this.child(
                                div()
                                    .p_3()
                                    .text_xs()
                                    .text_color(rgba(self.theme.faint))
                                    .child(self.tr(
                                        "no results · F4 jumps between matches",
                                        "没有结果 · F4 在命中之间跳转",
                                    )),
                            )
                        },
                    )
                    .when(row_count > 0, |this| {
                        this.child(
                            uniform_list("search-rows", row_count, processor)
                                .size_full()
                                .track_scroll(scroll),
                        )
                    }),
            )
            .into_any_element()
    }
    /// Render one flattened SEARCH result row.
    fn search_result_row(
        &self,
        groups: &[SearchGroup],
        hits: &[SearchHitText],
        row: SearchListRow,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match row {
            SearchListRow::Group { group } => {
                let Some(entry) = groups.get(group) else {
                    return div().into_any_element();
                };
                let collapsed = self
                    .file_search
                    .collapsed_files
                    .contains(entry.path.as_str());
                self.search_group_row(&entry.path, &entry.id, entry.hits.len(), collapsed, cx)
            }
            SearchListRow::File { index } => {
                let Some(text) = hits.get(index) else {
                    return div().into_any_element();
                };
                self.search_file_row(index, &text.id, &text.label, cx)
            }
            SearchListRow::Content { index } => {
                let Some(FileSearchHit::Content { preview, .. }) =
                    self.file_search.results.get(index)
                else {
                    return div().into_any_element();
                };
                let Some(text) = hits.get(index) else {
                    return div().into_any_element();
                };
                self.search_content_row(index, &text.id, &text.label, preview, cx)
            }
            SearchListRow::ContextBefore { index, offset } => {
                let Some(FileSearchHit::Content { context_before, .. }) =
                    self.file_search.results.get(index)
                else {
                    return div().into_any_element();
                };
                match context_before.get(offset) {
                    Some(text) => self.search_context_row(index, offset, false, text, cx),
                    None => div().into_any_element(),
                }
            }
            SearchListRow::ContextAfter { index, offset } => {
                let Some(FileSearchHit::Content { context_after, .. }) =
                    self.file_search.results.get(index)
                else {
                    return div().into_any_element();
                };
                match context_after.get(offset) {
                    Some(text) => self.search_context_row(index, offset, true, text, cx),
                    None => div().into_any_element(),
                }
            }
        }
    }

    fn search_group_row(
        &self,
        path: &SharedString,
        id: &SharedString,
        count: usize,
        collapsed: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let path_for_click = path.clone();
        kit::row(div().id(id.clone()), &self.theme, kit::RowProps::compact())
            .on_click(cx.listener(move |this, _event, window, cx| {
                window.focus(&this.search_focus, cx);
                let path = path_for_click.as_str();
                if !this.file_search.collapsed_files.remove(path) {
                    this.file_search.collapsed_files.insert(path.to_string());
                }
                this.file_search.view_revision += 1;
                cx.notify();
            }))
            .child(
                div()
                    .w(px(12.0))
                    .text_xs()
                    .text_color(rgba(self.theme.muted))
                    .child(if collapsed { "▸" } else { "▾" }),
            )
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .truncate()
                    .text_xs()
                    .text_color(rgba(self.theme.text))
                    .child(path.clone()),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgba(self.theme.faint))
                    .child(count.to_string()),
            )
            .into_any_element()
    }

    fn search_file_row(
        &self,
        index: usize,
        id: &SharedString,
        label: &SharedString,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let selected = index == self.file_search.index;
        kit::row(
            div().id(id.clone()),
            &self.theme,
            kit::RowProps {
                padding_left: 24.0,
                ..kit::RowProps::compact().selected(selected)
            },
        )
        .on_click(cx.listener(move |this, _event, window, cx| {
            window.focus(&this.search_focus, cx);
            this.file_search.index = index;
            this.open_file_search_hit(index, window, cx);
        }))
        .child(
            div()
                .flex_1()
                .truncate()
                .text_xs()
                .text_color(rgba(self.theme.text_secondary))
                .child(label.clone()),
        )
        .into_any_element()
    }

    fn search_content_row(
        &self,
        index: usize,
        id: &SharedString,
        line: &SharedString,
        preview: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let selected = index == self.file_search.index;
        kit::row(
            div().id(id.clone()),
            &self.theme,
            kit::RowProps {
                padding_left: 24.0,
                ..kit::RowProps::compact().selected(selected)
            },
        )
        .on_click(cx.listener(move |this, _event, window, cx| {
            window.focus(&this.search_focus, cx);
            this.file_search.index = index;
            this.open_file_search_hit(index, window, cx);
        }))
        .child(
            div()
                .w(px(36.0))
                .flex_shrink_0()
                .text_right()
                .text_xs()
                .text_color(rgba(self.theme.faint))
                .child(line.clone()),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .truncate()
                .text_xs()
                .text_color(rgba(if selected {
                    self.theme.text
                } else {
                    self.theme.text_secondary
                }))
                .child(preview.to_string()),
        )
        .into_any_element()
    }

    fn search_context_row(
        &self,
        index: usize,
        offset: usize,
        after: bool,
        text: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let selected = index == self.file_search.index;
        let side = if after { "after" } else { "before" };
        kit::row(
            div()
                .id(SharedString::from(format!(
                    "search-context-{side}-{index}-{offset}"
                )))
                .truncate()
                .text_color(rgba(self.theme.faint)),
            &self.theme,
            kit::RowProps {
                padding_left: 24.0,
                ..kit::RowProps::compact().selected(selected)
            },
        )
        .on_click(cx.listener(move |this, _event, window, cx| {
            window.focus(&this.search_focus, cx);
            this.file_search.index = index;
            this.open_file_search_hit(index, window, cx);
        }))
        .child(text.to_string())
        .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn content(path: &str, line: usize, before: &[&str], after: &[&str]) -> FileSearchHit {
        FileSearchHit::Content {
            path: path.to_string(),
            line,
            preview: format!("line {line}"),
            start: 0,
            end: 1,
            context_before: before.iter().map(|text| text.to_string()).collect(),
            context_after: after.iter().map(|text| text.to_string()).collect(),
        }
    }

    #[test]
    fn the_search_panel_keeps_the_configured_result_limit() {
        // The FILES quick search stays bound to 100; the SEARCH panel returns
        // everything the setting allows (independently of the remote limit in
        // `start_remote_file_search`).
        assert_eq!(local_search_limit(true, 20_000), 20_000);
        assert_eq!(local_search_limit(false, 20_000), QUICK_SEARCH_LIMIT);
        assert_eq!(local_search_limit(false, 40), 40);
    }

    #[test]
    fn search_rows_flatten_groups_context_and_collapse() {
        let results = vec![
            content("a.rs", 3, &["before"], &[]),
            content("a.rs", 9, &[], &["after"]),
            FileSearchHit::File {
                path: "b.rs".into(),
                name: "b.rs".into(),
            },
        ];
        let groups = vec![
            SearchGroup {
                path: SharedString::new("a.rs"),
                id: SharedString::new("search-group-a.rs"),
                hits: vec![0, 1],
            },
            SearchGroup {
                path: SharedString::new("b.rs"),
                id: SharedString::new("search-group-b.rs"),
                hits: vec![2],
            },
        ];

        // group a, context-before, hit, hit, context-after, group b, file b
        let rows = search_list_rows(&groups, &results, &HashSet::new());
        assert_eq!(rows.len(), 7);

        let collapsed = search_list_rows(&groups, &results, &HashSet::from(["a.rs".to_string()]));
        assert_eq!(collapsed.len(), 3); // group a, group b, file b
    }

    #[test]
    fn hit_texts_carry_the_row_id_and_label_of_each_result() {
        // These strings used to be formatted for every visible row on every
        // frame; the model now owns them, so the rendered text must not drift.
        let results = vec![
            content("a.rs", 12, &[], &[]),
            FileSearchHit::File {
                path: "b.rs".into(),
                name: "b.rs".into(),
            },
        ];
        let texts = search_hit_texts(&results);
        assert_eq!(texts[0].id.as_ref(), "search-hit-0");
        assert_eq!(texts[0].label.as_ref(), "12");
        assert_eq!(texts[1].id.as_ref(), "search-hit-1");
        assert_eq!(texts[1].label.as_ref(), "▤ b.rs");

        // A group header's path and id come from the same model.
        let (_, groups) = group_search_hits(&results);
        assert_eq!(groups[0].path.as_ref(), "a.rs");
        assert_eq!(groups[0].id.as_ref(), "search-group-a.rs");
        assert_eq!(groups[0].hits, vec![0]);
    }

    #[test]
    fn hits_are_grouped_by_file_in_search_order() {
        let results = vec![
            content("b.rs", 1, &[], &[]),
            content("a.rs", 2, &[], &[]),
            content("b.rs", 3, &[], &[]),
            FileSearchHit::File {
                path: "c.rs".into(),
                name: "c.rs".into(),
            },
        ];
        let (content_hits, groups) = group_search_hits(&results);
        assert_eq!(content_hits, 3);
        let summary: Vec<(&str, &[usize])> = groups
            .iter()
            .map(|group| (group.path.as_str(), group.hits.as_slice()))
            .collect();
        // First-seen order, and a repeated file keeps every hit.
        assert_eq!(
            summary,
            vec![
                ("b.rs", &[0usize, 2][..]),
                ("a.rs", &[1][..]),
                ("c.rs", &[3][..])
            ]
        );
    }
}
