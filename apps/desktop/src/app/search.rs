//! SEARCH view: content/name search, replace and the dock panel.
//!
//! Child module of `app`. Methods were moved out of `app.rs` mechanically and
//! still take `CobDeckApp`; they share the state defined in the parent module.

use super::*;

/// Width of the control column at the right of the query and replace rows.
/// Both rows reserve the same space, so the two inputs share one width and
/// line up exactly (VS Code's search layout does the same).
const SEARCH_CONTROLS_WIDTH: f32 = 86.0;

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

/// Group hits by file in the order the search produced them.
///
/// A `find` over the groups for every hit made this O(hits × files) per
/// frame; the index keeps it linear.
fn group_search_hits(results: &[FileSearchHit]) -> (usize, Vec<(String, Vec<usize>)>) {
    let mut groups: Vec<(String, Vec<usize>)> = Vec::new();
    let mut index_of: HashMap<String, usize> = HashMap::new();
    let mut content_hits = 0usize;
    for (index, hit) in results.iter().enumerate() {
        if matches!(hit, FileSearchHit::Content { .. }) {
            content_hits += 1;
        }
        let path = hit.path();
        match index_of.get(path) {
            Some(&group) => groups[group].1.push(index),
            None => {
                index_of.insert(path.to_string(), groups.len());
                groups.push((path.to_string(), vec![index]));
            }
        }
    }
    (content_hits, groups)
}

fn search_list_rows(
    groups: &[(String, Vec<usize>)],
    results: &[FileSearchHit],
    collapsed: &HashSet<String>,
) -> Vec<SearchListRow> {
    let mut rows = Vec::new();
    for (group, (path, indices)) in groups.iter().enumerate() {
        rows.push(SearchListRow::Group { group });
        if collapsed.contains(path) {
            continue;
        }
        for &index in indices {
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
            hidden: self.file_tree.explorer.show_hidden,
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
            use_gitignore: self.settings.search.use_gitignore,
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
        if let Some(remote) = self.active_remote() {
            format!("remote:{}", remote.root())
        } else if let Some(fs) = self.fs.as_ref() {
            format!("local:{}", fs.root().display())
        } else {
            "none".to_string()
        }
    }

    pub(super) fn clear_file_search(&mut self, cx: &mut Context<Self>) {
        self.file_search.generation += 1;
        self.file_search.query.clear();
        self.file_search.signature.clear();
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
        let context = self.file_search_context();
        if context != self.file_search.context {
            self.file_search.context = context;
            self.clear_file_search(cx);
            return;
        }
        let query = self.file_search.input.read(cx).value().trim().to_string();
        let include = self.file_search.include.read(cx).value().trim().to_string();
        let exclude = self.file_search.exclude.read(cx).value().trim().to_string();
        let signature = format!(
            "{query}\u{0}{}\u{0}{}\u{0}{}\u{0}{}\u{0}{}\u{0}{}\u{0}{}\u{0}{}\u{0}{include}\u{0}{exclude}",
            self.file_search.case_sensitive,
            self.file_search.whole_word,
            self.file_search.regex,
            self.file_search.preserve_case,
            self.file_search.smart_case,
            self.file_search.multiline,
            self.file_search.context_lines,
            self.file_search.max_results,
        );
        if signature == self.file_search.signature {
            return;
        }
        self.file_search.signature = signature;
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
        if self.active_remote().is_some() {
            self.start_remote_file_search(&query, cx);
        } else {
            self.start_local_file_search(&query, cx);
        }
    }

    pub(super) fn rerun_file_search(&mut self, cx: &mut Context<Self>) {
        self.file_search.signature.clear();
        self.sync_file_search(cx);
        cx.notify();
    }

    pub(super) fn start_local_file_search(&mut self, query: &str, cx: &mut Context<Self>) {
        let Some(fs) = self.fs.as_ref() else {
            self.file_search.error = Some("no workspace".to_string());
            self.file_search.busy = false;
            return;
        };
        let root = fs.root().to_path_buf();
        let query = query.to_string();
        let generation = self.file_search.generation;
        let excludes = self.settings.search.exclude.clone();
        self.file_search.busy = true;
        let mut options = self.search_options(cx);
        if !(self.show_dock && self.dock_tab == DockTab::Search) {
            // The FILES quick search renders a flat list; keep it bounded.
            options.limit = options.limit.min(100);
        }
        let (tx, rx) = async_channel::bounded(1);
        std::thread::spawn(move || {
            // Names are cheap compared with reading file bodies; give them a
            // shorter budget even inside a drive-sized workspace.
            let names = LocalFs::new(&root)
                .ok()
                .map(|mut fs| {
                    fs.set_excludes(excludes);
                    fs.find_with_timeout(&query, 40, Duration::from_millis(700))
                        .unwrap_or_default()
                })
                .unwrap_or_default();
            let contents = cob_search::search(&root, &query, &options);
            let _ = tx.send_blocking((names, contents));
        });
        cx.spawn(async move |this, cx| {
            let Ok((names, contents)) = rx.recv().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                if this.file_search.generation != generation {
                    return;
                }
                let names_truncated = names.len() >= 40;
                let mut hits: Vec<FileSearchHit> = names
                    .into_iter()
                    .map(|hit| FileSearchHit::File {
                        path: hit.path,
                        name: hit.name,
                    })
                    .collect();
                let (truncated, timed_out, error) = match contents {
                    Ok(response) => {
                        hits.extend(response.hits.into_iter().map(|hit| FileSearchHit::Content {
                            path: hit.path,
                            line: hit.line,
                            preview: hit.preview,
                            start: hit.start,
                            end: hit.end,
                            context_before: hit.context_before,
                            context_after: hit.context_after,
                        }));
                        (
                            names_truncated || response.truncated,
                            response.timed_out,
                            None,
                        )
                    }
                    Err(error) => (names_truncated, false, Some(error.to_string())),
                };
                hits.truncate(100);
                this.apply_file_search_results(generation, hits, truncated, timed_out, error, cx);
            });
        })
        .detach();
    }

    pub(super) fn start_remote_file_search(&mut self, query: &str, cx: &mut Context<Self>) {
        let Some(remote) = self.active_remote_git() else {
            self.file_search.busy = false;
            self.file_search.error = Some("remote workspace is not ready".to_string());
            return;
        };
        let generation = self.file_search.generation;
        self.file_search.busy = true;
        let query = query.to_string();
        // Context lines are not requested from remote grep: its `-C` output
        // mixes context and match lines with the same separator, which the
        // parser would report as matches. Local search keeps them.
        let options = self.search_options(cx);
        let limit = {
            let configured = if self.file_search.max_results == 0 {
                20_000
            } else {
                self.file_search.max_results.min(20_000)
            };
            if self.show_dock && self.dock_tab == DockTab::Search {
                configured
            } else {
                configured.min(80)
            }
        };
        let command = remote_search_command(
            &remote.root,
            &query,
            &options,
            RemoteSearchMode::Matches { limit },
        );
        let (tx, rx) = async_channel::bounded(1);
        runtime::runtime().spawn(async move {
            let result = remote
                .control
                .exec(&command, Duration::from_secs(6), 1024 * 1024)
                .await;
            let _ = tx.send(result).await;
        });
        cx.spawn(async move |this, cx| {
            let Ok(output) = rx.recv().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                if this.file_search.generation != generation {
                    return;
                }
                let output = match output {
                    Ok(output) => output,
                    Err(error) => {
                        this.apply_file_search_results(
                            generation,
                            Vec::new(),
                            false,
                            false,
                            Some(error.to_string()),
                            cx,
                        );
                        return;
                    }
                };
                let stdout = output.stdout_text();
                match parse_remote_file_search(&query, &stdout) {
                    Some((hits, truncated)) => this.apply_file_search_results(
                        generation,
                        hits,
                        truncated,
                        output.timed_out,
                        None,
                        cx,
                    ),
                    None => {
                        let error = output.stderr_text();
                        let error = if error.trim().is_empty() {
                            "remote search failed".to_string()
                        } else {
                            error.trim().to_string()
                        };
                        this.apply_file_search_results(
                            generation,
                            Vec::new(),
                            false,
                            output.timed_out,
                            Some(error),
                            cx,
                        );
                    }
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
            self.file_search.notice = Some(self.tr(
                "Select a content result to replace.",
                "请选择一条内容搜索结果。",
            ));
            cx.notify();
            return;
        };
        let query = self.file_search.input.read(cx).value().trim().to_string();
        if query.is_empty() {
            self.file_search.error = Some(self.tr("Enter a query first.", "请先输入搜索内容。"));
            cx.notify();
            return;
        }
        let replacement = self.file_search.replace.read(cx).value().to_string();
        let options = self.search_options(cx);
        if let Some(remote) = self.active_remote() {
            let generation = self.file_search.generation;
            let path_for_task = path.clone();
            let (tx, rx) = async_channel::bounded(1);
            runtime::runtime().spawn(async move {
                let result = async {
                    let content = remote.read_file(&path_for_task).await?;
                    // grep reports a line, not a byte offset. Locate the first
                    // match on that line and replace that occurrence.
                    let line_index = line.saturating_sub(1);
                    let line_start = content
                        .text
                        .split_inclusive('\n')
                        .take(line_index)
                        .map(str::len)
                        .sum::<usize>();
                    let line_end = content.text[line_start..]
                        .find('\n')
                        .map(|offset| line_start + offset)
                        .unwrap_or(content.text.len());
                    let line_text = &content.text[line_start..line_end];
                    let (local_start, local_end) =
                        cob_search::find_first_match(line_text, &query, &options)
                            .map_err(|error| RemoteFsError::Sftp(error.to_string()))?
                            .ok_or_else(|| {
                                RemoteFsError::Sftp(
                                    "the match moved; run the search again".to_string(),
                                )
                            })?;
                    let updated = cob_search::replace_at(
                        &content.text,
                        line_start + local_start,
                        line_start + local_end,
                        &query,
                        &replacement,
                        &options,
                    )
                    .map_err(|error| RemoteFsError::Sftp(error.to_string()))?;
                    remote
                        .write_file_encoded(
                            &path_for_task,
                            &updated,
                            content.encoding,
                            content.eol,
                            Some(content.etag.as_str()),
                            false,
                        )
                        .await?;
                    Ok::<(), RemoteFsError>(())
                }
                .await;
                let _ = tx.send(result.map_err(|error| error.to_string())).await;
            });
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
                            this.file_search.notice = Some(format!(
                                "1 {} · 1 {}",
                                this.tr("replacement", "处替换"),
                                this.tr("file", "个文件")
                            ));
                            this.rerun_file_search(cx);
                            this.refresh_remote_git(cx);
                        }
                        Err(error) => this.file_search.error = Some(error),
                    }
                    cx.notify();
                });
            })
            .detach();
            return;
        }
        let Some(fs) = self.fs.as_ref() else {
            return;
        };
        let content = match fs.read_file(&path) {
            Ok(content) => content,
            Err(error) => {
                self.file_search.error = Some(error.to_string());
                return;
            }
        };
        let updated =
            match cob_search::replace_at(&content.text, start, end, &query, &replacement, &options)
            {
                Ok(updated) => updated,
                Err(error) => {
                    self.file_search.error = Some(error.to_string());
                    cx.notify();
                    return;
                }
            };
        if let Err(error) = fs.write_file_encoded(
            &path,
            &updated,
            content.encoding,
            content.eol,
            Some(content.etag.as_str()),
            false,
        ) {
            self.file_search.error = Some(error.to_string());
            cx.notify();
            return;
        }
        self.file_search.error = None;
        self.reload_open_files(&[path.clone()]);
        self.refresh_local_inline_parent(&parent_path(&path));
        self.schedule_git_refresh(cx);
        self.rerun_file_search(cx);
        self.file_search.notice = Some(format!(
            "1 {} · 1 {}",
            self.tr("replacement", "处替换"),
            self.tr("file", "个文件")
        ));
        cx.notify();
    }

    pub(super) fn replace_all_file_search(&mut self, cx: &mut Context<Self>) {
        let query = self.file_search.input.read(cx).value().trim().to_string();
        if query.is_empty() {
            self.file_search.error = Some(self.tr("Enter a query first.", "请先输入搜索内容。"));
            cx.notify();
            return;
        }
        let replacement = self.file_search.replace.read(cx).value().to_string();
        if let Some(remote) = self.active_remote() {
            // Replace All must cover the whole workspace, not the truncated
            // result list the panel happens to show: ask grep for every file
            // that matches, then do the SFTP read-modify-write per file. Each
            // write keeps the etag check.
            let options = self.search_options(cx);
            let command = remote_search_command(
                remote.root(),
                &query,
                &options,
                RemoteSearchMode::Files { limit: 20_000 },
            );
            let generation = self.file_search.generation;
            self.file_search.notice = Some(self.tr("replacing…", "替换中…"));
            let timeout_message = self
                .tr(
                    "the remote search timed out; some files may be unchanged",
                    "远程搜索超时，部分文件可能未被替换",
                )
                .to_string();
            let truncated_message = self
                .tr(
                    "the remote file list was truncated; some files may be unchanged",
                    "远程文件列表被截断，部分文件可能未被替换",
                )
                .to_string();
            let too_large_message = self
                .tr(
                    "file is larger than the 5 MiB text limit; skipped",
                    "文件超过 5 MiB 文本上限，已跳过",
                )
                .to_string();
            let (tx, rx) = async_channel::bounded(1);
            let scan_control = remote.control().clone();
            runtime::runtime().spawn(async move {
                let mut previous = Vec::new();
                let mut replacements = 0usize;
                let mut errors = Vec::new();
                let mut updated_files: Vec<(String, String, String, u64)> = Vec::new();
                let listing = match scan_control
                    .exec(&command, Duration::from_secs(30), 1024 * 1024)
                    .await
                {
                    Ok(output) => output,
                    Err(error) => {
                        let _ = tx
                            .send((
                                previous,
                                replacements,
                                vec![format!("{error:#}")],
                                updated_files,
                            ))
                            .await;
                        return;
                    }
                };
                if listing.timed_out {
                    errors.push(timeout_message.clone());
                }
                if listing.exit_status.is_some_and(|status| status != 0)
                    && listing.stdout_text().trim().is_empty()
                {
                    let error = listing.stderr_text();
                    errors.push(if error.trim().is_empty() {
                        "remote search failed".to_string()
                    } else {
                        error.trim().to_string()
                    });
                }
                let mut listing_text = listing.stdout_text();
                if listing.truncated {
                    // The output cap can cut the last path in half; process
                    // only complete lines and tell the user the list is partial.
                    if let Some(index) = listing_text.rfind('\n') {
                        listing_text.truncate(index + 1);
                    } else {
                        listing_text.clear();
                    }
                    errors.push(truncated_message.clone());
                }
                let paths: Vec<String> = listing_text
                    .lines()
                    .map(str::trim)
                    .filter(|line| !line.is_empty())
                    .map(|line| line.trim_start_matches("./").to_string())
                    .collect();
                if paths.is_empty() && errors.is_empty() {
                    let _ = tx
                        .send((previous, replacements, errors, updated_files))
                        .await;
                    return;
                }
                for path in &paths {
                    let content = match remote.read_file(path).await {
                        Ok(content) => content,
                        Err(error) => {
                            errors.push(format!("{path}: {error}"));
                            continue;
                        }
                    };
                    if content.truncated {
                        // Writing the visible prefix back would truncate the
                        // file permanently; skip it and report why.
                        errors.push(format!("{path}: {too_large_message}"));
                        continue;
                    }
                    let (updated, count) = match cob_search::replace_all_in_text(
                        &content.text,
                        &query,
                        &replacement,
                        &options,
                    ) {
                        Ok(result) => result,
                        Err(error) => {
                            errors.push(format!("{path}: {error}"));
                            continue;
                        }
                    };
                    if count == 0 {
                        continue;
                    }
                    match remote
                        .write_file_encoded(
                            path,
                            &updated,
                            content.encoding,
                            content.eol,
                            Some(content.etag.as_str()),
                            false,
                        )
                        .await
                    {
                        Ok(etag) => {
                            replacements += count;
                            updated_files.push((
                                path.clone(),
                                updated.clone(),
                                etag,
                                updated.len() as u64,
                            ));
                            previous.push(ReplaceUndoEntry {
                                path: path.to_string(),
                                text: content.text,
                                encoding: content.encoding,
                                eol: content.eol,
                            });
                        }
                        Err(error) => errors.push(format!("{path}: {error}")),
                    }
                }
                let _ = tx
                    .send((previous, replacements, errors, updated_files))
                    .await;
            });
            cx.spawn(async move |this, cx| {
                let Ok((previous, replacements, errors, updated_files)) = rx.recv().await else {
                    return;
                };
                let _ = this.update(cx, |this, cx| {
                    if this.file_search.generation != generation {
                        return;
                    }
                    // Open tabs must follow the replacement, or their next
                    // save would conflict (or write the old text back).
                    this.reload_open_remote_files(&updated_files);
                    let files = previous.len();
                    this.file_search.replace_undo =
                        (!previous.is_empty()).then_some(ReplaceUndoBatch {
                            remote: true,
                            entries: previous,
                        });
                    this.file_search.notice = Some(format!(
                        "{} {} · {} {}",
                        replacements,
                        this.tr("replacements", "处替换"),
                        files,
                        this.tr("files", "个文件")
                    ));
                    if !errors.is_empty() {
                        this.file_search.error = Some(errors.join("\n"));
                    }
                    this.rerun_file_search(cx);
                    this.refresh_remote_git(cx);
                    cx.notify();
                });
            })
            .detach();
            return;
        }
        let Some(fs) = self.fs.as_ref() else {
            return;
        };
        let root = fs.root().to_path_buf();
        let mut options = self.search_options(cx);
        options.timeout_ms = 30_000;
        options.max_files = 20_000;
        let generation = self.file_search.generation;
        self.file_search.notice = Some(self.tr("replacing…", "替换中…"));
        let (tx, rx) = async_channel::bounded(1);
        std::thread::spawn(move || {
            let result = cob_search::replace_all(&root, &query, &replacement, &options);
            let _ = tx.send_blocking(result);
        });
        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.recv().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                if generation != this.file_search.generation {
                    return;
                }
                match result {
                    Ok(outcome) => {
                        let mut parents = HashSet::new();
                        for path in &outcome.changed_paths {
                            parents.insert(parent_path(path));
                        }
                        this.reload_open_files(&outcome.changed_paths);
                        for parent in parents {
                            this.refresh_local_inline_parent(&parent);
                        }
                        this.file_search.replace_undo =
                            (!outcome.previous.is_empty()).then_some(ReplaceUndoBatch {
                                remote: false,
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
                        this.schedule_git_refresh(cx);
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
                        }
                        this.file_search.notice = Some(notice);
                        cx.notify();
                    }
                    Err(error) => {
                        this.file_search.error = Some(error.to_string());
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
        if batch.remote {
            let Some(remote) = self.active_remote() else {
                return;
            };
            let generation = self.file_search.generation;
            let (tx, rx) = async_channel::bounded(1);
            runtime::runtime().spawn(async move {
                let mut errors = Vec::new();
                for entry in &batch.entries {
                    if let Err(error) = remote
                        .write_file_encoded(
                            &entry.path,
                            &entry.text,
                            entry.encoding,
                            entry.eol,
                            None,
                            true,
                        )
                        .await
                    {
                        errors.push(format!("{}: {error}", entry.path));
                    }
                }
                let _ = tx.send(errors).await;
            });
            cx.spawn(async move |this, cx| {
                let Ok(errors) = rx.recv().await else {
                    return;
                };
                let _ = this.update(cx, |this, cx| {
                    if this.file_search.generation != generation {
                        return;
                    }
                    this.file_search.error = (!errors.is_empty()).then(|| errors.join("\n"));
                    this.file_search.notice = Some(this.tr("replacements undone", "已撤销替换"));
                    this.rerun_file_search(cx);
                    this.refresh_remote_git(cx);
                    cx.notify();
                });
            })
            .detach();
            return;
        }
        let Some(fs) = self.fs.as_ref() else {
            return;
        };
        let mut errors = Vec::new();
        for entry in &batch.entries {
            if let Err(error) = fs.write_file_encoded(
                &entry.path,
                &entry.text,
                entry.encoding,
                entry.eol,
                None,
                true,
            ) {
                errors.push(format!("{}: {error}", entry.path));
            }
        }
        self.file_search.error = (!errors.is_empty()).then(|| errors.join("\n"));
        self.file_search.notice = Some(self.tr("replacements undone", "已撤销替换"));
        self.reload_open_files(
            &batch
                .entries
                .iter()
                .map(|entry| entry.path.clone())
                .collect::<Vec<_>>(),
        );
        self.schedule_git_refresh(cx);
        self.rerun_file_search(cx);
        cx.notify();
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
                // Keep the version moving forward: a fresh `OpenFile` starts at
                // 0, which would otherwise match the cached line index of the
                // text we are replacing.
                let version = editor.version.wrapping_add(1);
                *editor = OpenFile::from_content(content);
                editor.version = version;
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
            editor.version = editor.version.wrapping_add(1);
            editor.text = text.clone();
            editor.original = text.clone();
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
        let line = hit.line();
        if let Some(line) = line {
            self.open_at(&path, Some(line), window, cx);
        } else {
            self.open_path(&path, window, cx);
        }
        cx.notify();
    }

    /// The dedicated SEARCH view: options, include/exclude, grouped results
    /// and Replace with a one-step undo.
    pub(super) fn render_search(&self, cx: &mut Context<Self>) -> AnyElement {
        let toggle = |id: &'static str,
                      label: &'static str,
                      active: bool,
                      action: fn(&mut Self, &mut Window, &mut Context<Self>)| {
            div()
                .id(id)
                .w(px(20.0))
                .h(px(20.0))
                .rounded_sm()
                .flex()
                .items_center()
                .justify_center()
                .text_xs()
                .flex_shrink_0()
                .cursor_pointer()
                .when(active, |this| {
                    this.bg(rgba(theme::accent_bg()))
                        .text_color(rgba(theme::accent()))
                        .border_1()
                        .border_color(rgba(theme::accent_border()))
                })
                .when(!active, |this| {
                    this.text_color(rgba(theme::muted()))
                        .hover(|style| style.bg(rgba(theme::hover())))
                })
                .on_click(cx.listener(move |this, _event, window, cx| action(this, window, cx)))
                .child(label)
        };

        // Grouping and flattening are O(results) with per-hit string work, so
        // the model is reused until the hits or the collapsed set change.
        let revision = self.file_search.view_revision;
        let cached = {
            let cache = self.search_rows_cache.borrow();
            (cache.valid && cache.revision == revision)
                .then(|| (cache.content_hits, cache.groups.clone(), cache.rows.clone()))
        };
        let (content_hits, groups, rows) = match cached {
            Some(cached) => cached,
            None => {
                let (content_hits, groups) = group_search_hits(&self.file_search.results);
                let groups = Rc::new(groups);
                let rows = Rc::new(search_list_rows(
                    &groups,
                    &self.file_search.results,
                    &self.file_search.collapsed_files,
                ));
                let mut cache = self.search_rows_cache.borrow_mut();
                cache.revision = revision;
                cache.valid = true;
                cache.content_hits = content_hits;
                cache.groups = groups.clone();
                cache.rows = rows.clone();
                (content_hits, groups, rows)
            }
        };
        let row_count = rows.len();
        let groups_for_rows = groups.clone();
        let processor = cx.processor(move |this, range: Range<usize>, _window, cx| {
            let mut items = Vec::with_capacity(range.len());
            for index in range {
                if let Some(row) = rows.get(index) {
                    items.push(this.search_result_row(&groups_for_rows, *row, cx));
                }
            }
            items
        });
        let mut summary = if self.file_search.busy {
            self.tr("searching…", "搜索中…")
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
            summary.push_str(&self.tr("timed out", "已超时"));
        }
        if self.file_search.truncated {
            summary.push_str(" · ");
            summary.push_str(&self.tr("partial results", "结果已截断"));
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
                        div()
                            .id("search-replace-toggle")
                            .w(px(16.0))
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(rgba(theme::muted()))
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _event, window, cx| {
                                this.file_search.replace_open = !this.file_search.replace_open;
                                if this.file_search.replace_open {
                                    this.file_search.replace.read(cx).focus(window);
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
                                    div()
                                        .id("search-view-replace-one")
                                        .flex_1()
                                        .h(px(20.0))
                                        .rounded_sm()
                                        .bg(rgba(theme::input_bg()))
                                        .border_1()
                                        .border_color(rgba(theme::border_strong()))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .text_xs()
                                        .text_color(rgba(theme::text_secondary()))
                                        .cursor_pointer()
                                        .hover(|style| style.bg(rgba(theme::hover())))
                                        .on_click(cx.listener(|this, _event, _window, cx| {
                                            this.replace_selected_file_search_hit(cx);
                                        }))
                                        .child(self.tr("Replace", "替换")),
                                )
                                .child(
                                    div()
                                        .id("search-view-replace-all")
                                        .flex_1()
                                        .h(px(20.0))
                                        .rounded_sm()
                                        .bg(rgba(theme::accent_bg()))
                                        .border_1()
                                        .border_color(rgba(theme::accent_border()))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .text_xs()
                                        .text_color(rgba(theme::accent()))
                                        .cursor_pointer()
                                        .hover(|style| style.bg(rgba(theme::accent_hover())))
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
                                    div()
                                        .id("search-preserve-case")
                                        .text_xs()
                                        .text_color(rgba(if self.file_search.preserve_case {
                                            theme::accent()
                                        } else {
                                            theme::muted()
                                        }))
                                        .cursor_pointer()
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
                                    div()
                                        .id("search-multiline")
                                        .text_xs()
                                        .text_color(rgba(if self.file_search.multiline {
                                            theme::accent()
                                        } else {
                                            theme::muted()
                                        }))
                                        .cursor_pointer()
                                        .on_click(cx.listener(|this, _event, _window, cx| {
                                            this.file_search.multiline =
                                                !this.file_search.multiline;
                                            this.rerun_file_search(cx);
                                        }))
                                        .child(self.tr("multiline", "多行")),
                                )
                                .child(
                                    div()
                                        .id("search-context-less")
                                        .px_1()
                                        .text_xs()
                                        .text_color(rgba(theme::muted()))
                                        .cursor_pointer()
                                        .on_click(cx.listener(|this, _event, _window, cx| {
                                            this.adjust_search_context(-1, cx);
                                        }))
                                        .child("−"),
                                )
                                .child(div().text_xs().text_color(rgba(theme::faint())).child(
                                    format!(
                                        "{} {}",
                                        self.tr("context", "上下文"),
                                        self.file_search.context_lines
                                    ),
                                ))
                                .child(
                                    div()
                                        .id("search-context-more")
                                        .px_1()
                                        .text_xs()
                                        .text_color(rgba(theme::muted()))
                                        .cursor_pointer()
                                        .on_click(cx.listener(|this, _event, _window, cx| {
                                            this.adjust_search_context(1, cx);
                                        }))
                                        .child("+"),
                                )
                                .child(
                                    div()
                                        .id("search-max")
                                        .px_1()
                                        .text_xs()
                                        .text_color(rgba(theme::muted()))
                                        .cursor_pointer()
                                        .on_click(cx.listener(|this, _event, _window, cx| {
                                            this.cycle_search_max(cx);
                                        }))
                                        .child(if self.file_search.max_results == 0 {
                                            "max ∞".to_string()
                                        } else {
                                            format!("max {}", self.file_search.max_results)
                                        }),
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
                                .text_color(rgba(theme::dim()))
                                .child(summary),
                        )
                        .when(self.file_search.replace_undo.is_some(), |this| {
                            this.child(
                                div()
                                    .id("search-undo-replace")
                                    .text_xs()
                                    .text_color(rgba(theme::accent()))
                                    .cursor_pointer()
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
                        .text_color(rgba(theme::danger()))
                        .child(error),
                )
            })
            .when_some(self.file_search.notice.clone(), |this, notice| {
                this.child(
                    div()
                        .px_2()
                        .pb_1()
                        .text_xs()
                        .text_color(rgba(theme::info()))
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
                                    .text_color(rgba(theme::faint()))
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
                                .track_scroll(self.search_scroll.clone()),
                        )
                    }),
            )
            .into_any_element()
    }
    /// Render one flattened SEARCH result row.
    fn search_result_row(
        &self,
        groups: &[(String, Vec<usize>)],
        row: SearchListRow,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match row {
            SearchListRow::Group { group } => {
                let Some((path, indices)) = groups.get(group) else {
                    return div().into_any_element();
                };
                let collapsed = self.file_search.collapsed_files.contains(path);
                self.search_group_row(path, indices.len(), collapsed, cx)
            }
            SearchListRow::File { index } => {
                let Some(FileSearchHit::File { name, .. }) = self.file_search.results.get(index)
                else {
                    return div().into_any_element();
                };
                self.search_file_row(index, name, cx)
            }
            SearchListRow::Content { index } => {
                let Some(FileSearchHit::Content { line, preview, .. }) =
                    self.file_search.results.get(index)
                else {
                    return div().into_any_element();
                };
                self.search_content_row(index, *line, preview, cx)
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
        path: &str,
        count: usize,
        collapsed: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let path_for_click = path.to_string();
        div()
            .id(SharedString::from(format!("search-group-{path}")))
            .px_2()
            .h(px(22.0))
            .flex()
            .items_center()
            .gap_1()
            .cursor_pointer()
            .hover(|style| style.bg(rgba(theme::hover())))
            .on_click(cx.listener(move |this, _event, _window, cx| {
                if !this.file_search.collapsed_files.remove(&path_for_click) {
                    this.file_search
                        .collapsed_files
                        .insert(path_for_click.clone());
                }
                this.file_search.view_revision += 1;
                cx.notify();
            }))
            .child(
                div()
                    .w(px(12.0))
                    .text_xs()
                    .text_color(rgba(theme::muted()))
                    .child(if collapsed { "▸" } else { "▾" }),
            )
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .truncate()
                    .text_xs()
                    .text_color(rgba(theme::text()))
                    .child(path.to_string()),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgba(theme::faint()))
                    .child(count.to_string()),
            )
            .into_any_element()
    }

    fn search_file_row(&self, index: usize, name: &str, cx: &mut Context<Self>) -> AnyElement {
        let selected = index == self.file_search.index;
        div()
            .id(SharedString::from(format!("search-hit-{index}")))
            .pl(px(24.0))
            .pr_2()
            .h(px(22.0))
            .flex()
            .items_center()
            .gap_1()
            .cursor_pointer()
            .when(selected, |this| this.bg(rgba(theme::selected())))
            .hover(|style| style.bg(rgba(theme::hover())))
            .on_click(cx.listener(move |this, _event, window, cx| {
                this.file_search.index = index;
                this.open_file_search_hit(index, window, cx);
            }))
            .child(
                div()
                    .flex_1()
                    .truncate()
                    .text_xs()
                    .text_color(rgba(theme::text_secondary()))
                    .child(format!("▤ {name}")),
            )
            .into_any_element()
    }

    fn search_content_row(
        &self,
        index: usize,
        line: usize,
        preview: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let selected = index == self.file_search.index;
        div()
            .id(SharedString::from(format!("search-hit-{index}")))
            .pl(px(24.0))
            .pr_2()
            .h(px(22.0))
            .flex()
            .items_center()
            .gap_1()
            .cursor_pointer()
            .when(selected, |this| this.bg(rgba(theme::selected())))
            .hover(|style| style.bg(rgba(theme::hover())))
            .on_click(cx.listener(move |this, _event, window, cx| {
                this.file_search.index = index;
                this.open_file_search_hit(index, window, cx);
            }))
            .child(
                div()
                    .w(px(36.0))
                    .flex_shrink_0()
                    .text_right()
                    .text_xs()
                    .text_color(rgba(theme::faint()))
                    .child(line.to_string()),
            )
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .truncate()
                    .text_xs()
                    .text_color(rgba(if selected {
                        theme::text()
                    } else {
                        theme::text_secondary()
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
        div()
            .id(SharedString::from(format!(
                "search-context-{side}-{index}-{offset}"
            )))
            .pl(px(24.0))
            .pr_2()
            .h(px(22.0))
            .flex()
            .items_center()
            .truncate()
            .text_xs()
            .text_color(rgba(theme::faint()))
            .cursor_pointer()
            .when(selected, |this| this.bg(rgba(theme::selected())))
            .hover(|style| style.bg(rgba(theme::hover())))
            .on_click(cx.listener(move |this, _event, window, cx| {
                this.file_search.index = index;
                this.open_file_search_hit(index, window, cx);
            }))
            .child(text.to_string())
            .into_any_element()
    }
}

/// How a remote grep should report matches.
enum RemoteSearchMode {
    /// `grep -n` output, parsed into hits and capped at `limit` lines.
    Matches { limit: usize },
    /// `grep -l` output: one path per matching file, capped at `limit` files.
    Files { limit: usize },
}

/// Directories the remote search always skips. The local walker has the same
/// list; keeping it in one place here is what makes both backends agree.
const REMOTE_EXCLUDE_RE: &str =
    "(^|/)(\\.git|node_modules|target|dist|build|\\.next|\\.venv|venv|__pycache__)(/|$)";
const REMOTE_EXCLUDE_DIRS: &str = "--exclude-dir=.git --exclude-dir=node_modules --exclude-dir=target \
     --exclude-dir=dist --exclude-dir=build --exclude-dir=.next --exclude-dir=.venv \
     --exclude-dir=venv --exclude-dir=__pycache__";

fn remote_search_command(
    root: &str,
    query: &str,
    options: &SearchOptions,
    mode: RemoteSearchMode,
) -> String {
    let case_flag = if options.case_sensitive { "" } else { " -i" };
    let word_flag = if options.whole_word { " -w" } else { "" };
    let mode_flag = if options.regex { "-E" } else { "-F" };
    // grep's --include/--exclude match basenames; strip the leading `**/` that
    // the local glob expansion adds.
    let glob_flags = |patterns: &[String], flag: &str| -> String {
        patterns
            .iter()
            .map(|pattern| pattern.trim_start_matches("**/"))
            .filter(|pattern| !pattern.is_empty() && !pattern.contains('/'))
            .map(|pattern| format!("{flag}={}", shq(pattern)))
            .collect::<Vec<_>>()
            .join(" ")
    };
    let include_flags = glob_flags(&options.include, "--include");
    let exclude_flags = glob_flags(&options.exclude, "--exclude");
    match mode {
        RemoteSearchMode::Matches { limit } => format!(
            "cd {} || exit 1; find . -type f 2>/dev/null | grep -vE {} | head -1500; printf '\\n__COBDECK_FILE_SEARCH__\\n'; grep -RIn{}{}{} {include_flags} {exclude_flags} {REMOTE_EXCLUDE_DIRS} --binary-files=without-match -e {} . 2>/dev/null | head -{limit}",
            shq(root),
            shq(REMOTE_EXCLUDE_RE),
            case_flag,
            word_flag,
            mode_flag,
            shq(query),
        ),
        RemoteSearchMode::Files { limit } => format!(
            "cd {} || exit 1; grep -RIl{}{}{} {include_flags} {exclude_flags} {REMOTE_EXCLUDE_DIRS} -e {} . 2>/dev/null | head -{limit}",
            shq(root),
            case_flag,
            word_flag,
            mode_flag,
            shq(query),
        ),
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
            ("a.rs".to_string(), vec![0, 1]),
            ("b.rs".to_string(), vec![2]),
        ];

        // group a, context-before, hit, hit, context-after, group b, file b
        let rows = search_list_rows(&groups, &results, &HashSet::new());
        assert_eq!(rows.len(), 7);

        let collapsed = search_list_rows(&groups, &results, &HashSet::from(["a.rs".to_string()]));
        assert_eq!(collapsed.len(), 3); // group a, group b, file b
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
            .map(|(path, indices)| (path.as_str(), indices.as_slice()))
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
