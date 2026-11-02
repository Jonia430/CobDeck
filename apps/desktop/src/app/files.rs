//! Explorer / FILES: model sync, local and remote file operations, dock rows.
//!
//! Child module of `app`. Methods were moved out of `app.rs` mechanically and
//! still take `CobDeckApp`; they share the state defined in the parent module.

use super::*;

impl CobDeckApp {
    pub(super) fn apply_explorer_settings(&mut self) {
        let sort = self.explorer_sort();
        let show_hidden = self.settings.explorer.show_hidden;
        let nesting = NestingConfig::compile(
            self.settings.explorer.file_nesting,
            self.settings.explorer.file_nesting_expand,
            self.settings
                .explorer
                .file_nesting_patterns
                .iter()
                .map(|pattern| (pattern.parent.as_str(), pattern.children.as_str())),
        );
        let badges: Vec<BadgeRule> = self
            .settings
            .explorer
            .badges
            .iter()
            .filter_map(|rule| BadgeRule::new(&rule.pattern, &rule.label, rule.color.as_deref()))
            .collect();
        for explorer in [&mut self.file_tree.explorer, &mut self.remote_tree.explorer] {
            explorer.set_sort(sort);
            explorer.set_show_hidden(show_hidden);
            explorer.set_nesting(nesting.clone());
            explorer.set_badges(badges.clone());
        }
    }

    pub(super) fn cycle_explorer_sort(&mut self, cx: &mut Context<Self>) {
        let all = ExplorerSortOrder::ALL;
        let index = all
            .iter()
            .position(|order| *order == self.settings.explorer.sort_order)
            .unwrap_or(0);
        self.settings.explorer.sort_order = all[(index + 1) % all.len()];
        self.apply_explorer_settings();
        self.save_settings();
        cx.notify();
    }

    pub(super) fn toggle_show_hidden(&mut self, cx: &mut Context<Self>) {
        self.settings.explorer.show_hidden = !self.settings.explorer.show_hidden;
        self.apply_explorer_settings();
        self.save_settings();
        self.reload_tree();
        if self.active_remote().is_some() {
            // Hidden entries can sit anywhere in the tree, so drop the loaded
            // remote nodes instead of only refreshing the root.
            self.remote_tree.explorer.set_nodes(Vec::new());
            self.reload_remote_tree(cx);
        }
        cx.notify();
    }

    pub(super) fn sync_workspace_fs(&mut self, cx: &mut Context<Self>) {
        self.editor_fullscreen = false;
        self.dock_tab = DockTab::Files;
        // Editors are swapped with the workspace; the cached line index belongs
        // to the previous one.
        *self.editor_lines_cache.borrow_mut() = None;
        self.apply_explorer_settings();
        self.file_tree.explorer.clear_selection();
        self.file_dialog = None;
        self.inline_file_edit = None;
        self.file_undo.clear();
        self.file_error = None;
        if self.is_remote() {
            // A remote window has no local filesystem at all: FILES reads the
            // active pane's RemoteFs, and a watcher would be meaningless.
            self.fs = None;
            self.files_watcher = None;
            self.file_tree.explorer.set_nodes(Vec::new());
            self.file_tree.error = None;
            self.remote_tree.explorer.set_nodes(Vec::new());
            self.file_tree_scroll
                .scroll_to_item(0, gpui::ScrollStrategy::Top);
            self.remote_tree_scroll
                .scroll_to_item(0, gpui::ScrollStrategy::Top);
            self.sync_git();
            self.sync_remote_tree(cx);
            self.ensure_remote_workspace(cx);
            return;
        }
        self.fs = self
            .workspaces
            .active_root()
            .and_then(|root| LocalFs::new(root).ok());
        // A workspace switch must not merge the previous workspace's tree.
        self.file_tree.explorer.set_nodes(Vec::new());
        self.file_tree_scroll
            .scroll_to_item(0, gpui::ScrollStrategy::Top);
        self.remote_tree_scroll
            .scroll_to_item(0, gpui::ScrollStrategy::Top);
        self.reload_tree();
        self.sync_git();
        self.start_files_watcher(cx);
    }

    pub(super) fn sync_remote_tree(&mut self, cx: &mut Context<Self>) {
        let Some(fs) = self.active_remote() else {
            self.remote_tree = RemoteTreeState::default();
            return;
        };
        let root = fs.root().to_string();
        if self.remote_tree.root.as_deref() != Some(root.as_str()) {
            self.remote_tree = RemoteTreeState {
                root: Some(root),
                ..RemoteTreeState::default()
            };
            self.apply_explorer_settings();
            self.reload_remote_tree(cx);
        } else if self.remote_tree.explorer.is_empty()
            && !self.remote_tree.loading
            && self.remote_tree.error.is_none()
        {
            self.reload_remote_tree(cx);
        }
    }

    pub(super) fn reload_remote_tree(&mut self, cx: &mut Context<Self>) {
        let Some(fs) = self.active_remote() else {
            return;
        };
        let show_hidden = self.remote_tree.explorer.show_hidden();
        self.remote_tree.generation += 1;
        let generation = self.remote_tree.generation;
        self.remote_tree.loading = true;
        self.remote_tree.error = None;
        let (tx, rx) = async_channel::bounded(1);
        runtime::runtime().spawn(async move {
            let result = fs.list("", show_hidden).await;
            let _ = tx.send(result).await;
        });
        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.recv().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                if this.remote_tree.generation != generation {
                    return;
                }
                this.remote_tree.loading = false;
                match result {
                    Ok(listing) => {
                        let nodes = listing
                            .entries
                            .into_iter()
                            .map(remote_explorer_node)
                            .collect();
                        this.remote_tree.explorer.merge_roots(nodes);
                        this.remote_tree.error = None;
                    }
                    Err(error) => {
                        this.remote_tree.explorer.set_nodes(Vec::new());
                        this.remote_tree.error = Some(error.to_string());
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn toggle_remote_dir(&mut self, path: &str, cx: &mut Context<Self>) {
        let Some(node) = self.remote_tree.explorer.find(path) else {
            return;
        };
        let expanded = node.expanded;
        let loaded = node.loaded;
        if expanded {
            self.remote_tree.explorer.set_expanded(path, false);
            cx.notify();
            return;
        }
        if loaded {
            self.remote_tree.explorer.set_expanded(path, true);
            cx.notify();
            return;
        }

        let Some(fs) = self.active_remote() else {
            return;
        };
        let show_hidden = self.remote_tree.explorer.show_hidden();
        let generation = self.remote_tree.generation;
        let path_owned = path.to_string();
        let path_for_update = path.to_string();
        let (tx, rx) = async_channel::bounded(1);
        runtime::runtime().spawn(async move {
            let result = fs.list(&path_owned, show_hidden).await;
            let _ = tx.send(result).await;
        });
        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.recv().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                if this.remote_tree.generation != generation {
                    return;
                }
                match result {
                    Ok(listing) => {
                        let children = listing
                            .entries
                            .into_iter()
                            .map(remote_explorer_node)
                            .collect();
                        this.remote_tree
                            .explorer
                            .set_children(&path_for_update, children);
                        this.remote_tree.error = None;
                    }
                    Err(error) => {
                        let message = error.to_string();
                        this.remote_tree
                            .explorer
                            .set_error(&path_for_update, message.clone());
                        this.remote_tree.error = Some(message);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn upload_remote_file(&mut self, cx: &mut Context<Self>) {
        let Some(fs) = self.active_remote() else {
            return;
        };
        let selected = self
            .remote_tree
            .selected_path()
            .map(str::to_string)
            .unwrap_or_default();
        let directory = if !selected.is_empty() && self.remote_is_dir(&selected) {
            selected
        } else {
            selected
                .rsplit_once('/')
                .map(|(parent, _)| parent.to_string())
                .unwrap_or_default()
        };
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Upload file".into()),
        });
        let exists_label = self.tr("already exists", "已存在").to_string();
        cx.spawn(async move |this, cx| {
            let Ok(result) = receiver.await else {
                return;
            };
            let Some(paths) = result.ok().flatten() else {
                return;
            };
            let Some(source) = paths.into_iter().next() else {
                return;
            };
            let Some(name) = source.file_name().and_then(|name| name.to_str()) else {
                return;
            };
            let target = if directory.is_empty() {
                name.to_string()
            } else {
                format!("{directory}/{name}")
            };
            let target_for_task = target.clone();
            let (tx, rx) = async_channel::bounded(1);
            runtime::runtime().spawn(async move {
                let result = match tokio::fs::read(&source).await {
                    Ok(bytes) => match fs.exists(&target_for_task).await {
                        // Same rule as a local drop: never replace an existing
                        // file without telling the user.
                        Ok(true) => Err(format!("{exists_label}: {target_for_task}")),
                        Ok(false) => fs
                            .write_file(&target_for_task, &bytes)
                            .await
                            .map_err(|error| error.to_string()),
                        Err(error) => Err(error.to_string()),
                    },
                    Err(error) => Err(error.to_string()),
                };
                let _ = tx.send(result).await;
            });
            let Ok(result) = rx.recv().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(()) => {
                        this.refresh_remote_dir(&directory, cx);
                        this.remote_tree.explorer.select_only(&target);
                    }
                    Err(error) => this.remote_tree.error = Some(error),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn handle_dropped_files(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        if paths.is_empty() {
            return;
        }
        if let Some(fs) = self.active_remote() {
            let selected = self
                .remote_tree
                .selected_path()
                .map(str::to_string)
                .unwrap_or_default();
            let directory = if !selected.is_empty() && self.remote_is_dir(&selected) {
                selected
            } else {
                selected
                    .rsplit_once('/')
                    .map(|(parent, _)| parent.to_string())
                    .unwrap_or_default()
            };
            let directory_for_ui = directory.clone();
            let exists_label = self.tr("already exists", "已存在").to_string();
            let (tx, rx) = async_channel::bounded(1);
            runtime::runtime().spawn(async move {
                for source in paths {
                    let Some(name) = source.file_name().and_then(|name| name.to_str()) else {
                        continue;
                    };
                    let target = if directory.is_empty() {
                        name.to_string()
                    } else {
                        format!("{directory}/{name}")
                    };
                    let Ok(bytes) = std::fs::read(&source) else {
                        continue;
                    };
                    // Dragging onto an existing remote name must not silently
                    // overwrite it; the local drop path reports the same rule.
                    let written = match fs.exists(&target).await {
                        Ok(true) => Err(format!("{exists_label}: {target}")),
                        Ok(false) => fs
                            .write_file(&target, &bytes)
                            .await
                            .map_err(|error| error.to_string()),
                        Err(error) => Err(error.to_string()),
                    };
                    if let Err(error) = written {
                        let _ = tx.send(Err(error)).await;
                        return;
                    }
                }
                let _ = tx.send(Ok(())).await;
            });
            cx.spawn(async move |this, cx| {
                let Ok(result) = rx.recv().await else {
                    return;
                };
                let _ = this.update(cx, |this, cx| {
                    match result {
                        Ok(()) => this.refresh_remote_dir(&directory_for_ui, cx),
                        Err(path) => {
                            this.remote_tree.error = Some(format!("upload failed: {path}"))
                        }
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
        let root = fs.root().to_path_buf();
        let mut copied = 0;
        let mut undo_operations = Vec::new();
        let mut error = None;
        for source in paths {
            let Some(name) = source.file_name() else {
                continue;
            };
            let target = root.join(name);
            if target.exists() {
                error = Some(format!("already exists: {}", target.display()));
                continue;
            }
            let relative = target
                .strip_prefix(&root)
                .ok()
                .and_then(|path| path.to_str())
                .map(|path| path.replace('\\', "/"));
            match std::fs::copy(&source, &target) {
                Ok(_) => {
                    copied += 1;
                    if let Some(path) = relative {
                        undo_operations.push(FileUndo::Copied { path });
                    }
                }
                Err(error_value) => error = Some(error_value.to_string()),
            }
        }
        if copied > 0 {
            if undo_operations.len() == 1 {
                self.file_undo.push(undo_operations.remove(0));
            } else if !undo_operations.is_empty() {
                self.file_undo.push(FileUndo::Batch {
                    operations: undo_operations,
                });
            }
            self.reload_tree();
        }
        if let Some(error) = error {
            self.file_tree.error = Some(error);
        }
        cx.notify();
    }

    pub(super) fn download_remote_file(&mut self, cx: &mut Context<Self>) {
        let Some(fs) = self.active_remote() else {
            return;
        };
        let Some(path) = self.remote_tree.selected_path().map(str::to_string) else {
            return;
        };
        if self.remote_is_dir(&path) {
            return;
        }
        let Some(root) = self.workspaces.active_root() else {
            return;
        };
        let name = path.rsplit('/').next().unwrap_or("download").to_string();
        let target = root.join(&name);
        if target.exists() {
            self.remote_tree.error =
                Some(format!("local target already exists: {}", target.display()));
            return;
        }
        let path_for_task = path.clone();
        let target_for_task = target.clone();
        let (tx, rx) = async_channel::bounded(1);
        runtime::runtime().spawn(async move {
            // Read over SFTP and write the local copy on the runtime, never on
            // the UI thread: a large download used to freeze the window.
            let result = match fs.read_file(&path_for_task).await {
                Ok(file) => tokio::fs::write(&target_for_task, &file.bytes)
                    .await
                    .map_err(|error| error.to_string()),
                Err(error) => Err(error.to_string()),
            };
            let _ = tx.send(result).await;
        });
        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.recv().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(()) => {
                        this.remote_tree.explorer.select_only(&path);
                        this.remote_tree.error = None;
                    }
                    Err(error) => this.remote_tree.error = Some(error),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn open_remote_path(
        &mut self,
        path: &str,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Re-clicking the file that is already active is not a jump.
        if self.active_file().map(|file| file.path.as_str()) != Some(path) {
            self.remember_position(&NavPosition {
                path: path.to_string(),
                line: 0,
                column: 0,
            });
        }
        self.open_remote_at(path, None, 0, cx);
    }

    pub(super) fn open_remote_at(
        &mut self,
        path: &str,
        line: Option<usize>,
        column: usize,
        cx: &mut Context<Self>,
    ) {
        if let Some(index) = self.editors.iter().position(|file| file.path == path) {
            self.active_editor = index;
            self.focus_editor_pending = true;
            if let Some(file) = self.active_file_mut() {
                if let Some(line) = line {
                    file.cursor = line_column_offset(&file.text, line.saturating_sub(1), column);
                    self.reveal_editor_cursor();
                }
            }
            cx.notify();
            return;
        }
        let Some(fs) = self.active_remote() else {
            return;
        };
        let fs_for_open = fs.clone();
        let path_owned = path.to_string();
        let (tx, rx) = async_channel::bounded(1);
        runtime::runtime().spawn(async move {
            let result = fs.read_file(&path_owned).await;
            let _ = tx.send(result).await;
        });
        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.recv().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(content) => {
                        let mut file = OpenFile::from_remote(content, fs_for_open);
                        if let Some(line) = line {
                            file.cursor =
                                line_column_offset(&file.text, line.saturating_sub(1), column);
                        }
                        let reveal = this.settings.explorer.auto_reveal;
                        let preview = this.settings.editor.preview_tabs;
                        let path = file.path.clone();
                        this.set_active_file(file, preview, cx);
                        if reveal {
                            this.remote_tree.explorer.reveal(&path);
                        }
                        this.reveal_editor_cursor();
                        this.focus_editor_pending = true;
                    }
                    Err(error) => this.remote_tree.error = Some(error.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn reload_tree(&mut self) {
        let Some(fs) = self.fs.as_ref() else {
            self.file_tree.explorer.set_nodes(Vec::new());
            self.file_tree.error = Some("No workspace root available.".to_string());
            return;
        };
        let show_hidden = self.file_tree.explorer.show_hidden();
        match fs.list("", show_hidden) {
            Ok(listing) => {
                let nodes = listing.entries.into_iter().map(explorer_node).collect();
                self.file_tree.explorer.merge_roots(nodes);
                self.file_tree.error = None;
            }
            Err(error) => {
                self.file_tree.explorer.set_nodes(Vec::new());
                self.file_tree.error = Some(error.to_string());
            }
        }
    }

    /// Load and expand every ancestor of `path`, then select it. Missing
    /// directories are loaded on demand so "Reveal in Explorer" works for a
    /// file opened from search or the editor.
    pub(super) fn reveal_local_path(&mut self, path: &str) {
        let Some(fs) = self.fs.as_ref() else {
            return;
        };
        let show_hidden = self.file_tree.explorer.show_hidden();
        let parts: Vec<&str> = path.split('/').collect();
        let mut parent = String::new();
        for part in parts.iter().take(parts.len().saturating_sub(1)) {
            if !parent.is_empty() {
                parent.push('/');
            }
            parent.push_str(part);
            let loaded = self
                .file_tree
                .explorer
                .find(&parent)
                .is_some_and(|node| node.loaded);
            if !loaded && let Ok(listing) = fs.list(&parent, show_hidden) {
                let children = listing.entries.into_iter().map(explorer_node).collect();
                self.file_tree.explorer.set_children(&parent, children);
            }
            self.file_tree.explorer.set_expanded(&parent, true);
        }
        if self.file_tree.explorer.reveal(path) {
            self.file_tree.error = None;
        }
    }

    pub(super) fn toggle_dir(&mut self, path: &str) {
        let Some(fs) = self.fs.as_ref() else {
            return;
        };
        let show_hidden = self.file_tree.explorer.show_hidden();
        let Some(node) = self.file_tree.explorer.find(path) else {
            return;
        };
        let expanded = node.expanded;
        let loaded = node.loaded;
        if expanded {
            self.file_tree.explorer.set_expanded(path, false);
            return;
        }

        if !loaded {
            match fs.list(path, show_hidden) {
                Ok(listing) => {
                    let children = listing.entries.into_iter().map(explorer_node).collect();
                    self.file_tree.explorer.set_children(path, children);
                    self.file_tree.error = None;
                }
                Err(error) => {
                    let message = error.to_string();
                    self.file_tree.explorer.set_error(path, message.clone());
                    self.file_tree.error = Some(message);
                }
            }
        } else {
            self.file_tree.explorer.set_expanded(path, true);
        }
    }

    /// Expand or collapse the nested group of a file row. Nesting-disabled
    /// trees have no groups, so the model silently ignores the request.
    pub(super) fn toggle_nested_row(&mut self, path: &str, remote: bool) {
        if remote {
            self.remote_tree.explorer.toggle_nested(path);
        } else {
            self.file_tree.explorer.toggle_nested(path);
        }
    }

    pub(super) fn start_files_watcher(&mut self, cx: &mut Context<Self>) {
        self.files_watcher = None;
        let Some(root) = self.workspaces.active_root() else {
            return;
        };

        let (tx, rx) = async_channel::bounded(1);
        let (event_tx, event_rx) = std::sync::mpsc::channel();
        let watcher = notify::recommended_watcher(move |result| {
            let _ = event_tx.send(result);
        });
        let mut watcher = match watcher {
            Ok(watcher) => watcher,
            Err(error) => {
                log::warn!("file watcher: {error}");
                return;
            }
        };
        if let Err(error) = watcher.watch(&root, RecursiveMode::Recursive) {
            log::warn!("file watcher: {error}");
            return;
        }
        self.files_watcher = Some(watcher);

        std::thread::spawn(move || {
            while let Ok(first) = event_rx.recv() {
                let mut paths = Vec::new();
                collect_watch_event(first, &mut paths);

                // Coalesce a burst (save-all, branch checkout, npm install).
                let deadline = Instant::now() + Duration::from_millis(200);
                loop {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        break;
                    }
                    match event_rx.recv_timeout(remaining) {
                        Ok(event) => collect_watch_event(event, &mut paths),
                        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => break,
                        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return,
                    }
                }
                if paths.is_empty() {
                    continue;
                }
                if tx.send_blocking(paths).is_err() {
                    return;
                }
            }
        });

        cx.spawn(async move |this, cx| {
            while let Ok(paths) = rx.recv().await {
                let _ = this.update(cx, |this, cx| this.handle_files_changed(paths, cx));
            }
        })
        .detach();
    }

    pub(super) fn handle_files_changed(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        let Some(root) = self.workspaces.active_root() else {
            return;
        };
        let mut refresh_root = false;
        let mut dirs = HashSet::new();
        let mut git_relevant = false;
        let mut relatives = Vec::new();

        for path in paths {
            let Ok(relative) = path.strip_prefix(&root) else {
                continue;
            };
            let relative = relative.to_string_lossy().replace('\\', "/");
            if relative.is_empty() {
                refresh_root = true;
                git_relevant = true;
                continue;
            }
            relatives.push(relative.clone());
            if watch_path_ignored(&relative) {
                if relative == ".git" || relative.starts_with(".git/") {
                    git_relevant = true;
                }
                continue;
            }
            git_relevant = true;
            match relative.rsplit_once('/') {
                Some((parent, _)) if !parent.is_empty() => {
                    dirs.insert(parent.to_string());
                }
                _ => refresh_root = true,
            }
        }

        if refresh_root {
            self.reload_tree();
        }
        for dir in dirs {
            self.refresh_tree_dir(&dir);
        }
        self.handle_external_file_changes(&relatives, cx);
        if git_relevant {
            self.schedule_git_refresh(cx);
        }
        cx.notify();
    }

    /// Keep open editors in sync with the watcher. Clean buffers reload; dirty
    /// buffers only get a conflict marker; deleted files become orphans.
    pub(super) fn handle_external_file_changes(
        &mut self,
        paths: &[String],
        cx: &mut Context<Self>,
    ) {
        if paths.is_empty() || self.editors.is_empty() {
            return;
        }
        let close_on_delete = self.settings.editor.close_on_file_delete;
        let mut remove = Vec::new();
        let mut reloaded = false;
        {
            let Some(fs) = self.fs.as_ref() else {
                return;
            };
            for (index, editor) in self.editors.iter_mut().enumerate() {
                if editor.remote.is_some()
                    || editor.diff.is_some()
                    || !paths.iter().any(|path| path == &editor.path)
                {
                    continue;
                }
                match fs.stat(&editor.path) {
                    Err(_) => {
                        editor.orphan = true;
                        editor.external_change = Some(ExternalChange {
                            mtime: 0,
                            size: 0,
                            deleted: true,
                        });
                        if close_on_delete && !editor.dirty() {
                            remove.push(index);
                        }
                    }
                    Ok(_) => {
                        editor.orphan = false;
                        let Ok(content) = fs.read_file(&editor.path) else {
                            continue;
                        };
                        if !editor.dirty() {
                            if content.etag != editor.etag {
                                let cursor = editor.cursor;
                                let preview = editor.tab_preview;
                                let version = editor.version.wrapping_add(1);
                                *editor = OpenFile::from_content(content);
                                editor.version = version;
                                editor.cursor = editor_floor_char_boundary(&editor.text, cursor);
                                editor.tab_preview = preview;
                                reloaded = true;
                            }
                            editor.external_change = None;
                        } else if content.etag != editor.etag {
                            editor.external_change = Some(ExternalChange {
                                mtime: content.mtime,
                                size: content.size,
                                deleted: false,
                            });
                        }
                    }
                }
            }
        }
        if reloaded {
            // Reloaded buffers get a new `OpenFile`; drop the virtualized line
            // index so the next frame rebuilds it from the new text.
            *self.editor_lines_cache.borrow_mut() = None;
        }
        if remove.is_empty() {
            if reloaded {
                cx.notify();
            }
            return;
        }
        for index in remove.into_iter().rev() {
            self.editors.remove(index);
            if self.active_editor >= self.editors.len() {
                self.active_editor = self.editors.len().saturating_sub(1);
            }
        }
        cx.notify();
    }

    pub(super) fn refresh_tree_dir(&mut self, dir: &str) {
        let Some(fs) = self.fs.as_ref() else {
            return;
        };
        let show_hidden = self.file_tree.explorer.show_hidden();
        let loaded = self
            .file_tree
            .explorer
            .find(dir)
            .is_some_and(|node| node.loaded);
        if !loaded {
            return;
        }

        match fs.list(dir, show_hidden) {
            Ok(listing) => {
                let children = listing.entries.into_iter().map(explorer_node).collect();
                self.file_tree.explorer.merge_children(dir, children);
                self.file_tree.error = None;
            }
            Err(error) => {
                self.file_tree.explorer.set_error(dir, error.to_string());
            }
        }
    }

    /// Mirror a local FILES copy into the OS clipboard as `CF_HDROP` so the
    /// files can be pasted into Explorer or another application. Remote paths
    /// only exist on the server, so they stay in the in-app clipboard.
    pub(super) fn copy_local_files_to_system_clipboard(&self, paths: &[String], remote: bool) {
        if remote || paths.is_empty() {
            return;
        }
        let Some(fs) = self.fs.as_ref() else {
            return;
        };
        let absolute: Vec<PathBuf> = paths.iter().map(|path| fs.root().join(path)).collect();
        if !crate::clipboard::copy_files(&absolute) {
            log::debug!(
                "system clipboard did not accept {} file path(s)",
                absolute.len()
            );
        }
    }

    pub(super) fn paste_files(&mut self, target: Option<String>, cx: &mut Context<Self>) {
        let Some(clipboard) = self.file_clipboard.clone() else {
            return;
        };
        if clipboard.paths.is_empty() {
            return;
        }
        self.paste_clipboard(clipboard, target, true, cx);
    }

    /// Paste an explicit set of paths. `clear_cut` is false for a drag, which
    /// must not consume the user's file clipboard.
    pub(super) fn paste_clipboard(
        &mut self,
        clipboard: FileClipboard,
        target: Option<String>,
        clear_cut: bool,
        cx: &mut Context<Self>,
    ) {
        if clipboard.paths.is_empty() {
            return;
        }
        let target_dir = self.paste_target_dir(clipboard.remote, target.as_deref());
        if clipboard.remote {
            self.paste_remote_files(clipboard, target_dir, clear_cut, cx);
        } else {
            self.paste_local_files(clipboard, target_dir, clear_cut, cx);
        }
    }

    /// Paste destination for Ctrl+V: a single selected folder is the target,
    /// a single selected file pastes beside it, and no/multiple selection
    /// pastes at the workspace root.
    pub(super) fn paste_target_from_selection(&self, remote: bool) -> Option<String> {
        let explorer = self.explorer_for(remote);
        let path = explorer.single_selection()?;
        if explorer.find(path).is_some_and(ExplorerNode::is_dir) {
            Some(path.to_string())
        } else {
            Some(parent_path(path))
        }
    }

    pub(super) fn paste_target_dir(&self, remote: bool, target: Option<&str>) -> String {
        let Some(path) = target else {
            return String::new();
        };
        let is_dir = if remote {
            self.remote_is_dir(path)
        } else {
            self.file_tree
                .explorer
                .find(path)
                .is_some_and(ExplorerNode::is_dir)
        };
        if is_dir {
            path.to_string()
        } else {
            parent_path(path)
        }
    }

    pub(super) fn handle_file_drop(
        &mut self,
        drag: FileDrag,
        target: Option<String>,
        remote: bool,
        copy: bool,
        cx: &mut Context<Self>,
    ) {
        if drag.remote != remote || drag.paths.is_empty() {
            return;
        }
        let target_dir = self.paste_target_dir(remote, target.as_deref());
        let explorer = self.explorer_for(remote);
        let paths: Vec<String> = drag
            .paths
            .iter()
            .filter(|path| {
                if !copy && parent_path(path) == target_dir {
                    return false;
                }
                let is_dir = explorer.find(path).is_some_and(ExplorerNode::is_dir);
                let prefix = format!("{path}/");
                !is_dir || (target_dir != **path && !target_dir.starts_with(&prefix))
            })
            .cloned()
            .collect();
        if paths.is_empty() {
            return;
        }

        if !target_dir.is_empty()
            && !self
                .explorer_for(remote)
                .find(&target_dir)
                .is_some_and(|node| node.expanded)
        {
            if remote {
                self.toggle_remote_dir(&target_dir, cx);
            } else {
                self.toggle_dir(&target_dir);
            }
        }

        let target = (!target_dir.is_empty()).then_some(target_dir);
        self.paste_clipboard(
            FileClipboard {
                paths,
                cut: !copy,
                remote,
            },
            target,
            false,
            cx,
        );
    }

    /// Resolve a move that collided with an existing name. `overwrite` replaces
    /// the target (via the trash); otherwise the moved entry keeps a `copy`
    /// suffix.
    pub(super) fn resolve_move_conflict(&mut self, overwrite: bool, cx: &mut Context<Self>) {
        let Some(pending) = self.pending_move_conflict.take() else {
            return;
        };
        if pending.remote {
            self.resolve_remote_move_conflict(pending, overwrite, cx);
            return;
        }
        let (destinations, error, source_dirs, mut undo_operations) = {
            let Some(fs) = self.fs.as_ref() else {
                return;
            };
            let root = fs.root().to_path_buf();
            let mut destinations = Vec::new();
            let mut source_dirs = HashSet::new();
            let mut undo_operations = Vec::new();
            let mut error = None;
            for source in &pending.clipboard.paths {
                if source.is_empty() {
                    continue;
                }
                let source_dir = parent_path(source);
                source_dirs.insert(source_dir.clone());
                if source_dir == pending.target_dir {
                    destinations.push(source.clone());
                    continue;
                }
                let name = source.rsplit('/').next().unwrap_or(source);
                let destination = if overwrite {
                    cob_fs::join_rel(&pending.target_dir, name)
                } else {
                    let Some(destination) =
                        unique_local_destination(&root, &pending.target_dir, name)
                    else {
                        error = Some(format!(
                            "{}: {name}",
                            self.tr(
                                "too many copies in the target folder",
                                "目标文件夹中的副本数量过多"
                            )
                        ));
                        break;
                    };
                    destination
                };
                if overwrite && fs.stat(&destination).is_ok() {
                    if let Err(error_value) = fs.delete_to_trash(&destination) {
                        error = Some(error_value.to_string());
                        break;
                    }
                }
                match fs.rename(source, &destination) {
                    Ok(()) => {
                        undo_operations.push(FileUndo::Moved {
                            from: source.clone(),
                            to: destination.clone(),
                        });
                        destinations.push(destination);
                    }
                    Err(error_value) => {
                        error = Some(error_value.to_string());
                        break;
                    }
                }
            }
            (destinations, error, source_dirs, undo_operations)
        };
        if undo_operations.len() == 1 {
            self.file_undo.push(undo_operations.remove(0));
        } else if !undo_operations.is_empty() {
            self.file_undo.push(FileUndo::Batch {
                operations: undo_operations,
            });
        }
        self.reload_tree();
        if !pending.target_dir.is_empty() {
            self.refresh_tree_dir(&pending.target_dir);
        }
        for dir in source_dirs {
            if !dir.is_empty() {
                self.refresh_tree_dir(&dir);
            }
        }
        if let Some(first) = destinations.first() {
            self.file_tree.explorer.select_only(first);
        }
        if pending.clear_cut && pending.clipboard.cut && error.is_none() {
            self.file_clipboard = None;
        }
        self.file_tree.error = error;
        self.schedule_git_refresh(cx);
        cx.notify();
    }

    /// Finish an SFTP move after the user chose overwrite or keep-both.
    ///
    /// Overwrite renames the target aside first, then moves the source in and
    /// removes the backup. If the source move fails, the backup is moved back:
    /// the remote side has no recycle bin, so deleting the target up front
    /// would lose it on a failed rename.
    fn resolve_remote_move_conflict(
        &mut self,
        pending: PendingMoveConflict,
        overwrite: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(fs) = self.active_remote() else {
            return;
        };
        let target_dir = pending.target_dir.clone();
        let target_for_ui = target_dir.clone();
        let clipboard = pending.clipboard.clone();
        let clear_cut = pending.clear_cut;
        let too_many = self
            .tr(
                "too many copies in the target folder",
                "目标文件夹中的副本数量过多",
            )
            .to_string();
        let (tx, rx) = async_channel::bounded(1);
        runtime::runtime().spawn(async move {
            let mut destinations = Vec::new();
            let mut source_dirs = HashSet::new();
            let mut error = None;
            let mut existing: HashSet<String> = match fs.list(&target_dir, true).await {
                Ok(listing) => listing
                    .entries
                    .into_iter()
                    .map(|entry| entry.name)
                    .collect(),
                Err(error_value) => {
                    let _ = tx
                        .send((Vec::new(), Some(error_value.to_string()), HashSet::new()))
                        .await;
                    return;
                }
            };

            for source in &clipboard.paths {
                if source.is_empty() {
                    continue;
                }
                let source_dir = parent_path(source);
                source_dirs.insert(source_dir.clone());
                if source_dir == target_dir {
                    destinations.push(source.clone());
                    continue;
                }
                let name = source.rsplit('/').next().unwrap_or(source);
                let destination_name = if overwrite {
                    name.to_string()
                } else {
                    let Some(unique) = unique_remote_destination(name, &existing) else {
                        error = Some(format!("{too_many}: {name}"));
                        break;
                    };
                    unique
                };
                existing.insert(destination_name.clone());
                let destination = if target_dir.is_empty() {
                    destination_name
                } else {
                    format!("{target_dir}/{destination_name}")
                };

                if overwrite && fs.exists(&destination).await.unwrap_or(false) {
                    let backup = format!(
                        "{destination}.cobdeck-old-{}",
                        std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map(|elapsed| elapsed.as_millis())
                            .unwrap_or(0)
                    );
                    if let Err(error_value) = fs.rename(&destination, &backup).await {
                        error = Some(error_value.to_string());
                        break;
                    }
                    match fs.rename(source, &destination).await {
                        Ok(()) => {
                            let _ = fs.delete(&backup, true).await;
                            destinations.push(destination);
                        }
                        Err(error_value) => {
                            // Put the original back; the move failed.
                            let _ = fs.rename(&backup, &destination).await;
                            error = Some(format!("{error_value}; the original entry was restored"));
                            break;
                        }
                    }
                } else {
                    match fs.rename(source, &destination).await {
                        Ok(()) => destinations.push(destination),
                        Err(error_value) => {
                            error = Some(error_value.to_string());
                            break;
                        }
                    }
                }
            }
            let _ = tx.send((destinations, error, source_dirs)).await;
        });

        cx.spawn(async move |this, cx| {
            let Ok((destinations, error, source_dirs)) = rx.recv().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                this.refresh_remote_dir(&target_for_ui, cx);
                for dir in source_dirs {
                    if !dir.is_empty() && dir != target_for_ui {
                        this.refresh_remote_dir(&dir, cx);
                    }
                }
                this.remote_tree.error = error.clone();
                if clear_cut && clipboard.cut && error.is_none() {
                    this.file_clipboard = None;
                }
                if let Some(first) = destinations.first() {
                    this.remote_tree.explorer.select_only(first);
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn paste_local_files(
        &mut self,
        clipboard: FileClipboard,
        target_dir: String,
        clear_cut: bool,
        cx: &mut Context<Self>,
    ) {
        // A move that would overwrite an existing name asks first; copies keep
        // the incremental `copy` naming instead.
        if clipboard.cut {
            let mut conflict = false;
            if let Some(fs) = self.fs.as_ref() {
                for source in &clipboard.paths {
                    if source.is_empty() || parent_path(source) == target_dir {
                        continue;
                    }
                    let name = source.rsplit('/').next().unwrap_or(source);
                    let destination = cob_fs::join_rel(&target_dir, name);
                    if fs.stat(&destination).is_ok() {
                        conflict = true;
                        break;
                    }
                }
            }
            if conflict {
                self.pending_move_conflict = Some(PendingMoveConflict {
                    clipboard,
                    target_dir,
                    clear_cut,
                    remote: false,
                });
                cx.notify();
                return;
            }
        }
        let (destinations, error, source_dirs, mut undo_operations) = {
            let Some(fs) = self.fs.as_ref() else {
                return;
            };
            let root = fs.root().to_path_buf();
            let mut destinations = Vec::new();
            let mut source_dirs = HashSet::new();
            let mut undo_operations = Vec::new();
            let mut error = None;

            for source in &clipboard.paths {
                if source.is_empty() {
                    continue;
                }
                let source_dir = parent_path(source);
                source_dirs.insert(source_dir.clone());
                if clipboard.cut && source_dir == target_dir {
                    destinations.push(source.clone());
                    continue;
                }

                let name = source.rsplit('/').next().unwrap_or(source);
                let Some(destination) = unique_local_destination(&root, &target_dir, name) else {
                    error = Some(format!(
                        "{}: {name}",
                        self.tr(
                            "too many copies in the target folder",
                            "目标文件夹中的副本数量过多"
                        )
                    ));
                    break;
                };
                let result = if clipboard.cut {
                    fs.rename(source, &destination)
                } else {
                    fs.copy(source, &destination)
                };
                match result {
                    Ok(()) => {
                        if clipboard.cut {
                            undo_operations.push(FileUndo::Moved {
                                from: source.clone(),
                                to: destination.clone(),
                            });
                        } else {
                            undo_operations.push(FileUndo::Copied {
                                path: destination.clone(),
                            });
                        }
                        destinations.push(destination);
                    }
                    Err(error_value) => {
                        error = Some(error_value.to_string());
                        break;
                    }
                }
            }
            (destinations, error, source_dirs, undo_operations)
        };

        if undo_operations.len() == 1 {
            self.file_undo.push(undo_operations.remove(0));
        } else if !undo_operations.is_empty() {
            self.file_undo.push(FileUndo::Batch {
                operations: undo_operations,
            });
        }
        self.reload_tree();
        if !target_dir.is_empty() {
            self.refresh_tree_dir(&target_dir);
        }
        for dir in source_dirs {
            if !dir.is_empty() {
                self.refresh_tree_dir(&dir);
            }
        }
        if let Some(first) = destinations.first() {
            self.file_tree.explorer.select_only(first);
        }
        if clear_cut && clipboard.cut && error.is_none() {
            self.file_clipboard = None;
        }
        self.file_tree.error = error;
        cx.notify();
    }

    pub(super) fn paste_remote_files(
        &mut self,
        clipboard: FileClipboard,
        target_dir: String,
        clear_cut: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(fs) = self.active_remote() else {
            return;
        };
        let clipboard_for_ui = clipboard.clone();
        let target_for_ui = target_dir.clone();
        let too_many = self
            .tr(
                "too many copies in the target folder",
                "目标文件夹中的副本数量过多",
            )
            .to_string();
        let (tx, rx) = async_channel::bounded(1);
        runtime::runtime().spawn(async move {
            let mut destinations = Vec::new();
            let mut source_dirs = HashSet::new();
            let mut error = None;
            let mut existing: HashSet<String> = match fs.list(&target_dir, true).await {
                Ok(listing) => listing
                    .entries
                    .into_iter()
                    .map(|entry| entry.name)
                    .collect(),
                Err(error_value) => {
                    let _ = tx
                        .send((
                            Vec::new(),
                            Some(error_value.to_string()),
                            HashSet::new(),
                            false,
                        ))
                        .await;
                    return;
                }
            };

            // A move that would overwrite a different entry asks first, like
            // the local flow. Copies keep the automatic `copy` naming.
            if clipboard.cut && remote_move_has_conflict(&clipboard.paths, &target_dir, &existing) {
                let _ = tx.send((Vec::new(), None, HashSet::new(), true)).await;
                return;
            }

            for source in &clipboard.paths {
                if source.is_empty() {
                    continue;
                }
                let source_dir = parent_path(source);
                source_dirs.insert(source_dir.clone());
                if clipboard.cut && source_dir == target_dir {
                    destinations.push(source.clone());
                    continue;
                }

                let name = source.rsplit('/').next().unwrap_or(source);
                let destination_name = if clipboard.cut {
                    name.to_string()
                } else {
                    let Some(destination_name) = unique_remote_destination(name, &existing) else {
                        error = Some(format!("{too_many}: {name}"));
                        break;
                    };
                    destination_name
                };
                existing.insert(destination_name.clone());
                let destination = if target_dir.is_empty() {
                    destination_name
                } else {
                    format!("{target_dir}/{destination_name}")
                };

                let result = if clipboard.cut {
                    fs.rename(source, &destination).await
                } else {
                    // Copies of directories recurse on the remote side.
                    fs.copy(source, &destination).await
                };
                match result {
                    Ok(()) => destinations.push(destination),
                    Err(error_value) => {
                        error = Some(error_value.to_string());
                        break;
                    }
                }
            }
            let _ = tx.send((destinations, error, source_dirs, false)).await;
        });

        cx.spawn(async move |this, cx| {
            let Ok((destinations, error, source_dirs, conflict)) = rx.recv().await else {
                return;
            };
            if conflict {
                let _ = this.update(cx, |this, cx| {
                    this.pending_move_conflict = Some(PendingMoveConflict {
                        clipboard: clipboard_for_ui,
                        target_dir: target_for_ui,
                        clear_cut,
                        remote: true,
                    });
                    cx.notify();
                });
                return;
            }
            let _ = this.update(cx, |this, cx| {
                this.refresh_remote_dir(&target_for_ui, cx);
                for dir in source_dirs {
                    if !dir.is_empty() && dir != target_for_ui {
                        this.refresh_remote_dir(&dir, cx);
                    }
                }
                this.remote_tree.error = error.clone();
                if clear_cut && clipboard_for_ui.cut && error.is_none() {
                    this.file_clipboard = None;
                }
                if let Some(first) = destinations.first() {
                    this.remote_tree.explorer.select_only(first);
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn open_path(&mut self, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        let target = NavPosition {
            path: path.to_string(),
            line: 0,
            column: 0,
        };
        // Clicking a file that is already open should focus its tab, not
        // reload it from disk and throw away edits that have not been saved.
        if let Some(index) = self.editors.iter().position(|file| file.path == path) {
            // Re-clicking the file that is already active is not a jump.
            if index != self.active_editor {
                self.remember_position(&target);
            }
            self.active_editor = index;
            self.focus_editor_pending = true;
            if self.settings.explorer.auto_reveal {
                self.reveal_local_path(path);
            }
            window.activate_window();
            cx.notify();
            return;
        }
        let Some(fs) = self.fs.as_ref() else {
            return;
        };
        let content = match fs.read_file(path) {
            Ok(content) => content,
            Err(error) => {
                self.file_tree.error = Some(error.to_string());
                cx.notify();
                return;
            }
        };
        self.remember_position(&target);
        let preview = self.settings.editor.preview_tabs;
        self.set_active_file(OpenFile::from_content(content), preview, cx);
        if self.settings.explorer.auto_reveal {
            self.reveal_local_path(path);
        }
        window.activate_window();
        self.focus_editor_pending = true;
        cx.notify();
    }

    pub(super) fn open_file_delete_dialog(&mut self, path: String, cx: &mut Context<Self>) {
        let remote = self.active_remote().is_some();
        let recyclable = !remote && self.fs.as_ref().is_some_and(|fs| fs.can_recycle());
        self.file_dialog = Some(FileDialog {
            path,
            remote,
            busy: false,
            recyclable,
        });
        self.file_error = None;
        if !self.settings.explorer.confirm_delete {
            // `explorer.confirmDelete = false`: delete without a modal.
            self.commit_file_dialog(cx);
            return;
        }
        cx.notify();
    }

    pub(super) fn remote_is_dir(&self, path: &str) -> bool {
        self.remote_tree
            .explorer
            .find(path)
            .is_some_and(ExplorerNode::is_dir)
    }

    pub(super) fn start_inline_file_new(
        &mut self,
        remote: bool,
        directory: bool,
        target: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The context menu passes the row it was opened on. A menu opened on
        // empty space passes None and creates at the workspace root, even when
        // some unrelated row is still selected.
        let selected = target.unwrap_or_default();
        let selected_is_dir = if selected.is_empty() {
            false
        } else if remote {
            self.remote_is_dir(&selected)
        } else {
            self.file_tree
                .explorer
                .find(&selected)
                .is_some_and(ExplorerNode::is_dir)
        };
        let parent = inline_new_parent(&selected, selected_is_dir);
        let anchor = (!selected.is_empty()).then_some(selected.clone());

        // VS Code expands the selected folder and creates inside it. Only open
        // a collapsed folder: toggling an already expanded one would close it.
        if selected_is_dir
            && !self
                .explorer_for(remote)
                .find(&selected)
                .is_some_and(|node| node.expanded)
        {
            if remote {
                self.toggle_remote_dir(&selected, cx);
            } else {
                self.toggle_dir(&selected);
            }
        }

        let placeholder = if directory {
            self.tr("folder name", "目录名")
        } else {
            self.tr("file name", "文件名")
        };
        let input = cx.new(|cx| TextField::new("", placeholder, false, cx).compact());
        input.read(cx).focus(window);
        self.inline_file_generation = self.inline_file_generation.wrapping_add(1);
        self.inline_file_edit = Some(InlineFileEdit {
            generation: self.inline_file_generation,
            action: if directory {
                InlineFileAction::NewDir
            } else {
                InlineFileAction::NewFile
            },
            input,
            remote,
            parent,
            anchor,
            error: None,
            busy: false,
            auto_commit_attempted: false,
        });
        self.file_error = None;
        if remote {
            self.remote_tree.error = None;
        } else {
            self.file_tree.error = None;
        }
        cx.notify();
    }

    pub(super) fn start_inline_file_rename(
        &mut self,
        remote: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let selected = if remote {
            self.remote_tree.selected_path()
        } else {
            self.file_tree.selected_path()
        };
        let Some(path) = selected.map(str::to_string) else {
            return;
        };
        let Some(name) = path.rsplit('/').next().filter(|name| !name.is_empty()) else {
            return;
        };
        let input = cx.new(|cx| {
            TextField::new(name, "", false, cx)
                .compact()
                .select_all_on_type()
        });
        input.read(cx).focus(window);
        self.inline_file_generation = self.inline_file_generation.wrapping_add(1);
        self.inline_file_edit = Some(InlineFileEdit {
            generation: self.inline_file_generation,
            action: InlineFileAction::Rename { path: path.clone() },
            input,
            remote,
            parent: parent_path(&path),
            anchor: Some(path),
            error: None,
            busy: false,
            auto_commit_attempted: false,
        });
        self.file_error = None;
        if remote {
            self.remote_tree.error = None;
        } else {
            self.file_tree.error = None;
        }
        cx.notify();
    }

    pub(super) fn explorer_for(&self, remote: bool) -> &ExplorerState {
        if remote {
            &self.remote_tree.explorer
        } else {
            &self.file_tree.explorer
        }
    }

    pub(super) fn explorer_mut(&mut self, remote: bool) -> &mut ExplorerState {
        if remote {
            &mut self.remote_tree.explorer
        } else {
            &mut self.file_tree.explorer
        }
    }

    pub(super) fn set_inline_file_error(&mut self, message: String, cx: &mut Context<Self>) {
        let remote = self
            .inline_file_edit
            .as_ref()
            .is_some_and(|edit| edit.remote);
        if let Some(edit) = self.inline_file_edit.as_mut() {
            edit.error = Some(message.clone());
            edit.busy = false;
        }
        if remote {
            self.remote_tree.error = Some(message);
        } else {
            self.file_tree.error = Some(message);
        }
        cx.notify();
    }

    /// Cancel the inline editor when it holds nothing but whitespace. Clicking
    /// elsewhere with an empty name means "never mind", not "please type a
    /// name"; a prefilled rename keeps its value and commits as before.
    /// Returns true when the editor was cancelled, so the caller can carry on
    /// with the click that moved focus away.
    pub(super) fn cancel_empty_inline_edit(&mut self, cx: &mut Context<Self>) -> bool {
        let empty = self
            .inline_file_edit
            .as_ref()
            .is_some_and(|edit| edit.input.read(cx).value().trim().is_empty());
        if empty {
            self.clear_inline_file_error();
            self.inline_file_edit = None;
            cx.notify();
        }
        empty
    }

    /// Drop an empty inline name once focus has moved to another panel. Click
    /// handlers already resolve the FILES cases; this covers clicks into the
    /// editor or a terminal, so no dangling row survives until the next key.
    pub(super) fn sync_inline_file_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let state = {
            let Some(edit) = self.inline_file_edit.as_ref() else {
                return;
            };
            if edit.busy {
                return;
            }
            let input = edit.input.read(cx);
            (
                input.is_focused(window),
                input.is_composing(),
                input.value().trim().is_empty(),
            )
        };
        if state.0 || state.1 {
            // Focus is back in the field; a later blur may try again.
            if let Some(edit) = self.inline_file_edit.as_mut() {
                edit.auto_commit_attempted = false;
            }
            return;
        }
        if state.2 {
            self.clear_inline_file_error();
            self.inline_file_edit = None;
            cx.notify();
            return;
        }
        // VS Code creates the entry as soon as the field loses focus with a
        // name in it. Only the first blur tries, so an invalid name shows its
        // error once instead of being retried on every frame.
        if self
            .inline_file_edit
            .as_ref()
            .is_some_and(|edit| edit.auto_commit_attempted)
        {
            return;
        }
        if let Some(edit) = self.inline_file_edit.as_mut() {
            edit.auto_commit_attempted = true;
        }
        self.commit_inline_file_edit(window, cx);
    }

    /// Resolve the inline editor because a click moved focus away. An empty
    /// name is abandoned; a typed name is committed. Returns false when the
    /// click must stop because the editor is still busy or its save failed.
    pub(super) fn finish_inline_file_edit(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.inline_file_edit.is_none() || self.cancel_empty_inline_edit(cx) {
            return true;
        }
        self.commit_inline_file_edit(window, cx);
        self.inline_file_edit.is_none()
    }

    pub(super) fn clear_inline_file_error(&mut self) {
        if self
            .inline_file_edit
            .as_ref()
            .is_some_and(|edit| edit.remote)
        {
            self.remote_tree.error = None;
        } else {
            self.file_tree.error = None;
        }
    }

    pub(super) fn commit_inline_file_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(edit) = self.inline_file_edit.as_ref() else {
            return;
        };
        if edit.busy {
            return;
        }
        let remote = edit.remote;
        let generation = edit.generation;
        let action = edit.action.clone();
        let parent = edit.parent.clone();
        let value = edit.input.read(cx).value().trim().to_string();
        if value.is_empty() {
            self.set_inline_file_error(self.tr("Enter a name.", "请输入名称。"), cx);
            return;
        }
        if cob_fs::validate_name(&value).is_err() {
            self.set_inline_file_error(
                self.tr(
                    "The name contains an invalid character.",
                    "名称包含无效字符。",
                ),
                cx,
            );
            return;
        }
        let path = cob_fs::join_rel(&parent, &value);
        if matches!(&action, InlineFileAction::Rename { path: from } if *from == path) {
            self.clear_inline_file_error();
            self.inline_file_edit = None;
            cx.notify();
            return;
        }

        if let Some(edit) = self.inline_file_edit.as_mut() {
            edit.error = None;
            edit.busy = true;
        }

        if remote {
            let Some(fs) = self.active_remote() else {
                self.set_inline_file_error(
                    self.tr("Remote workspace is not connected.", "远程工作区未连接。"),
                    cx,
                );
                return;
            };
            let action_for_task = action.clone();
            let path_for_task = path.clone();
            let (tx, rx) = async_channel::bounded(1);
            runtime::runtime().spawn(async move {
                let result = match action_for_task {
                    // `create_file` refuses an existing name; `write_file`
                    // would silently truncate it.
                    InlineFileAction::NewFile => fs
                        .create_file(&path_for_task)
                        .await
                        .map_err(|error| error.to_string()),
                    InlineFileAction::NewDir => fs
                        .create_dir(&path_for_task)
                        .await
                        .map_err(|error| error.to_string()),
                    InlineFileAction::Rename { path: from } => fs
                        .rename(&from, &path_for_task)
                        .await
                        .map_err(|error| error.to_string()),
                };
                let _ = tx.send(result).await;
            });
            cx.spawn(async move |this, cx| {
                let Ok(result) = rx.recv().await else {
                    return;
                };
                let _ = this.update(cx, |this, cx| {
                    let matches_edit = this.inline_file_edit.as_ref().is_some_and(|edit| {
                        edit.generation == generation
                            && edit.remote
                            && edit.action == action
                            && edit.parent == parent
                    });
                    if !matches_edit {
                        return;
                    }
                    match result {
                        Ok(()) => {
                            this.inline_file_edit = None;
                            this.remote_tree.error = None;
                            if let InlineFileAction::Rename { path: from } = &action {
                                this.rename_open_editor(from, &path);
                            }
                            this.refresh_remote_dir(&parent, cx);
                            this.remote_tree.explorer.select_only(&path);
                            if matches!(action, InlineFileAction::NewFile) {
                                this.open_remote_at(&path, None, 0, cx);
                            }
                            cx.notify();
                        }
                        Err(error) => this.set_inline_file_error(error, cx),
                    }
                });
            })
            .detach();
            return;
        }

        let result = {
            let Some(fs) = self.fs.as_ref() else {
                self.set_inline_file_error(
                    self.tr("No workspace root available.", "没有可用的工作区根目录。"),
                    cx,
                );
                return;
            };
            match &action {
                InlineFileAction::NewFile => fs.create_file(&path).map(|_| ()),
                InlineFileAction::NewDir => fs.create_dir(&path).map(|_| ()),
                InlineFileAction::Rename { path: from } => fs.rename(from, &path),
            }
            .map_err(|error| error.to_string())
        };

        match result {
            Ok(()) => {
                self.inline_file_edit = None;
                self.file_tree.error = None;
                self.file_undo.push(match &action {
                    InlineFileAction::NewFile | InlineFileAction::NewDir => {
                        FileUndo::Created { path: path.clone() }
                    }
                    InlineFileAction::Rename { path: from } => FileUndo::Renamed {
                        from: from.clone(),
                        to: path.clone(),
                    },
                });
                if let InlineFileAction::Rename { path: from } = &action {
                    self.rename_open_editor(from, &path);
                }
                self.refresh_local_inline_parent(&parent);
                self.file_tree.explorer.select_only(&path);
                if matches!(action, InlineFileAction::NewFile) {
                    self.open_path(&path, window, cx);
                }
                self.schedule_git_refresh(cx);
                cx.notify();
            }
            Err(error) => self.set_inline_file_error(error, cx),
        }
    }

    pub(super) fn rename_open_editor(&mut self, from: &str, to: &str) {
        let root = self.fs.as_ref().map(|fs| fs.root().to_path_buf());
        for editor in &mut self.editors {
            // A diff tab's `path` is a label; rename the real file it records
            // and rebuild the label. Otherwise saving the right side would
            // recreate the old path.
            if let Some(view) = editor.diff.clone() {
                {
                    let mut borrowed = view.borrow_mut();
                    let Some(path) = renamed_path(&borrowed.diff.path, from, to) else {
                        continue;
                    };
                    borrowed.diff.path = path.clone();
                    if let Some(orig) = borrowed.orig_path.as_deref()
                        && let Some(renamed) = renamed_path(orig, from, to)
                    {
                        borrowed.orig_path = Some(renamed);
                    }
                    editor.path = diff_tab_label(&path, borrowed.diff.staged);
                    editor.save_path = Some(path.clone());
                }
                if editor.remote.is_none()
                    && let Some(root) = root.as_ref()
                {
                    let path = editor.save_path.as_deref().unwrap_or_default();
                    editor.abs_path = root.join(path);
                }
                continue;
            }
            let Some(path) = renamed_path(&editor.path, from, to) else {
                continue;
            };
            editor.path = path;
            if editor.remote.is_none()
                && let Some(root) = root.as_ref()
            {
                editor.abs_path = root.join(&editor.path);
            }
            editor.language = cob_fs::language_for(
                std::path::Path::new(&editor.path)
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .unwrap_or(""),
            )
            .to_string();
        }
    }

    pub(super) fn refresh_local_inline_parent(&mut self, parent: &str) {
        if parent.is_empty() {
            self.reload_tree();
            return;
        }
        let loaded = self
            .file_tree
            .explorer
            .find(parent)
            .is_some_and(|node| node.loaded);
        if loaded {
            self.refresh_tree_dir(parent);
            self.file_tree.explorer.set_expanded(parent, true);
        } else {
            self.reload_tree();
        }
    }

    pub(super) fn refresh_remote_dir(&mut self, dir: &str, cx: &mut Context<Self>) {
        let Some(fs) = self.active_remote() else {
            return;
        };
        let show_hidden = self.remote_tree.explorer.show_hidden();
        let generation = self.remote_tree.generation;
        let dir = dir.to_string();
        let dir_for_task = dir.clone();
        let (tx, rx) = async_channel::bounded(1);
        runtime::runtime().spawn(async move {
            let result = fs.list(&dir_for_task, show_hidden).await;
            let _ = tx.send(result).await;
        });
        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.recv().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                if this.remote_tree.generation != generation {
                    return;
                }
                match result {
                    Ok(listing) => {
                        let children = listing
                            .entries
                            .into_iter()
                            .map(remote_explorer_node)
                            .collect();
                        if dir.is_empty() {
                            this.remote_tree.explorer.merge_roots(children);
                        } else {
                            this.remote_tree.explorer.merge_children(&dir, children);
                            this.remote_tree.explorer.set_expanded(&dir, true);
                        }
                        this.remote_tree.error = None;
                    }
                    Err(error) => {
                        let message = error.to_string();
                        if dir.is_empty() {
                            this.remote_tree.error = Some(message);
                        } else {
                            this.remote_tree.explorer.set_error(&dir, message.clone());
                            this.remote_tree.error = Some(message);
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Drop file-operation state that belongs to the workspace being left.
    /// A pending move, clipboard paths, file undo and the diff-revert patch
    /// all name paths relative to the old root; applying any of them after a
    /// switch would touch the wrong files.
    pub(super) fn reset_file_operation_state(&mut self) {
        self.file_clipboard = None;
        self.pending_move_conflict = None;
        self.inline_file_edit = None;
        self.file_undo = UndoStack::default();
        self.diff_revert_undo = None;
    }

    pub(super) fn forget_editors_under(&mut self, path: &str) {
        // Removing tabs before the active one shifts its index; only clamping
        // afterwards selected a different tab.
        // Diff tabs keep the real file in `save_path` (`path` is only the tab
        // label), so comparing `path` alone would leave a diff tab alive for a
        // file that no longer exists and let it write the old path back.
        let removed_before = self
            .editors
            .iter()
            .take(self.active_editor)
            .filter(|editor| path_is_under(editor_file_path(editor), path))
            .count();
        let before = self.editors.len();
        self.editors
            .retain(|editor| !path_is_under(editor_file_path(editor), path));
        if self.editors.len() != before {
            self.active_editor = self
                .active_editor
                .saturating_sub(removed_before)
                .min(self.editors.len().saturating_sub(1));
        }
    }

    pub(super) fn undo_file_operation(&mut self, cx: &mut Context<Self>) {
        let Some(undo) = self.file_undo.pop() else {
            return;
        };
        match self.apply_file_undo(undo) {
            Ok(selection) => {
                if let Some(path) = selection {
                    self.file_tree.explorer.select_only(&path);
                }
                self.file_tree.error = None;
                self.schedule_git_refresh(cx);
                cx.notify();
            }
            Err(error) => {
                self.file_tree.error = Some(error);
                cx.notify();
            }
        }
    }

    pub(super) fn apply_file_undo(&mut self, undo: FileUndo) -> Result<Option<String>, String> {
        match undo {
            FileUndo::Batch { operations } => {
                let mut selection = None;
                for operation in operations.into_iter().rev() {
                    selection = self.apply_file_undo(operation)?;
                }
                Ok(selection)
            }
            FileUndo::Created { path } | FileUndo::Copied { path } => {
                let missing = self.tr("No workspace root available.", "没有可用的工作区根目录。");
                let fs = self.fs.as_ref().ok_or(missing)?;
                fs.delete_to_trash(&path)
                    .map_err(|error| error.to_string())?;
                self.forget_editors_under(&path);
                let parent = parent_path(&path);
                self.refresh_local_inline_parent(&parent);
                Ok((!parent.is_empty()).then_some(parent))
            }
            FileUndo::Renamed { from, to } | FileUndo::Moved { from, to } => {
                let missing = self.tr("No workspace root available.", "没有可用的工作区根目录。");
                let fs = self.fs.as_ref().ok_or(missing)?;
                fs.rename(&to, &from).map_err(|error| error.to_string())?;
                self.rename_open_editor(&to, &from);
                let from_parent = parent_path(&from);
                let to_parent = parent_path(&to);
                self.refresh_local_inline_parent(&from_parent);
                if to_parent != from_parent {
                    self.refresh_local_inline_parent(&to_parent);
                }
                Ok(Some(from))
            }
            FileUndo::Trashed { path } => {
                let missing = self.tr("No workspace root available.", "没有可用的工作区根目录。");
                let fs = self.fs.as_ref().ok_or(missing)?;
                fs.restore_from_trash(&path)
                    .map_err(|error| error.to_string())?;
                let parent = parent_path(&path);
                self.refresh_local_inline_parent(&parent);
                Ok(Some(path))
            }
        }
    }

    /// Editors under `path` with unsaved changes. Deleting the file (or a
    /// directory containing it) would destroy the only copy, so the delete is
    /// refused until the user saves or closes them.
    pub(super) fn dirty_editors_under(&self, path: &str) -> Vec<String> {
        self.editors
            .iter()
            .filter(|editor| {
                let target = editor.save_path.as_deref().unwrap_or(&editor.path);
                editor.dirty() && path_is_under(target, path)
            })
            .map(|editor| {
                editor
                    .save_path
                    .clone()
                    .unwrap_or_else(|| editor.path.clone())
            })
            .collect()
    }

    pub(super) fn commit_file_dialog(&mut self, cx: &mut Context<Self>) {
        let Some(dialog) = self.file_dialog.as_ref() else {
            return;
        };
        if dialog.busy {
            return;
        }
        let path = dialog.path.clone();
        let remote = dialog.remote;
        let parent = parent_path(&path);
        let dirty = self.dirty_editors_under(&path);
        if !dirty.is_empty() {
            self.file_error = Some(format!(
                "{} {}",
                self.tr(
                    "Save or close these files before deleting:",
                    "删除前请先保存或关闭这些文件："
                ),
                dirty.join(", ")
            ));
            self.file_dialog = None;
            cx.notify();
            return;
        }

        if remote {
            let Some(fs) = self.active_remote() else {
                return;
            };
            if let Some(dialog) = self.file_dialog.as_mut() {
                dialog.busy = true;
            }
            let path_for_task = path.clone();
            let path_for_ui = path.clone();
            let parent_for_ui = parent.clone();
            let (tx, rx) = async_channel::bounded(1);
            runtime::runtime().spawn(async move {
                let result = match fs.delete_file(&path_for_task).await {
                    Ok(()) => Ok(()),
                    Err(_) => fs
                        .delete_dir(&path_for_task)
                        .await
                        .map_err(|error| error.to_string()),
                };
                let _ = tx.send(result).await;
            });
            cx.spawn(async move |this, cx| {
                let Ok(result) = rx.recv().await else {
                    return;
                };
                let _ = this.update(cx, |this, cx| {
                    let dialog_matches = this
                        .file_dialog
                        .as_ref()
                        .is_some_and(|dialog| dialog.path == path_for_ui);
                    match result {
                        Ok(()) => {
                            this.editors
                                .retain(|editor| !path_is_under(&editor.path, &path_for_ui));
                            this.active_editor =
                                this.active_editor.min(this.editors.len().saturating_sub(1));
                            if dialog_matches {
                                this.file_dialog = None;
                                this.file_error = None;
                            }
                            this.refresh_remote_dir(&parent_for_ui, cx);
                            if !parent_for_ui.is_empty() {
                                this.remote_tree.explorer.select_only(&parent_for_ui);
                            }
                            cx.notify();
                        }
                        Err(error) => {
                            if dialog_matches {
                                if let Some(dialog) = this.file_dialog.as_mut() {
                                    dialog.busy = false;
                                }
                                this.file_error = Some(error);
                            }
                            cx.notify();
                        }
                    }
                });
            })
            .detach();
            return;
        }

        let Some(fs) = self.fs.clone() else {
            return;
        };
        if let Some(dialog) = self.file_dialog.as_mut() {
            dialog.busy = true;
        }
        // The delete goes through the shell and can block on a slow or locked
        // volume, so it runs on a worker thread and the modal stays responsive.
        let path_for_task = path.clone();
        let (tx, rx) = async_channel::bounded(1);
        std::thread::spawn(move || {
            let _ = tx.send_blocking(fs.delete_to_trash(&path_for_task));
        });
        let path_for_ui = path.clone();
        let parent_for_ui = parent.clone();
        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.recv().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                let dialog_matches = this
                    .file_dialog
                    .as_ref()
                    .is_some_and(|dialog| dialog.path == path_for_ui);
                match result {
                    Ok(outcome) => {
                        this.forget_editors_under(&path_for_ui);
                        // Only a real trash entry can be restored, so a host
                        // that permanently deletes must not offer an undo.
                        if outcome == DeleteOutcome::Recycled {
                            this.file_undo.push(FileUndo::Trashed {
                                path: path_for_ui.clone(),
                            });
                        }
                        if dialog_matches {
                            this.file_dialog = None;
                            this.file_error = None;
                        }
                        this.refresh_local_inline_parent(&parent_for_ui);
                        if !parent_for_ui.is_empty() {
                            this.file_tree.explorer.select_only(&parent_for_ui);
                        }
                        this.schedule_git_refresh(cx);
                        cx.notify();
                    }
                    Err(error) => {
                        if dialog_matches {
                            if let Some(dialog) = this.file_dialog.as_mut() {
                                dialog.busy = false;
                            }
                            this.file_error = Some(error.to_string());
                        }
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    pub(super) fn insert_selected_path(&mut self, cx: &mut Context<Self>) {
        if let Some(remote) = self.active_remote() {
            if let Some(path) = self.remote_tree.selected_path().map(str::to_string) {
                let text = format!(
                    "{}/{}",
                    remote.root().trim_end_matches('/'),
                    path.trim_start_matches('/')
                );
                let quoted = cob_agent::quote_shell_token(&text, ShellKind::Posix);
                if let Some((_, pane_id)) = self.active_ids() {
                    if let Some(pane) = self.panes.get(&pane_id) {
                        if pane.kind == SessionKind::Ssh {
                            pane.session.write(format!("{quoted} "));
                        }
                    }
                }
                cx.notify();
                return;
            }
        }
        let Some(path) = self.file_tree.selected_path().map(str::to_string) else {
            return;
        };
        let Some(fs) = self.fs.as_ref() else {
            return;
        };
        let abs = fs.root().join(path);
        let Some(text) = abs.to_str() else {
            return;
        };
        let shell = local_shell_kind();
        let quoted = cob_agent::quote_shell_token(text, shell);
        if let Some((_, pane_id)) = self.active_ids() {
            if let Some(pane) = self.panes.get(&pane_id) {
                if pane.kind == SessionKind::Local {
                    pane.session.write(format!("{quoted} "));
                }
            }
        }
        cx.notify();
    }

    /// Drop file paths into a pane's shell input.
    ///
    /// Dropping from FILES/GIT onto a terminal is a path hand-off to the
    /// shell/agent, so it never moves or copies the files themselves. The drag
    /// carries the absolute root it came from (workspace or Git repo), so the
    /// inserted path stays correct even when the pane belongs to another
    /// checkout; quoting follows the target pane (POSIX for SSH).
    pub(super) fn insert_dropped_paths(
        &mut self,
        tab_id: &str,
        pane_id: &str,
        drag: FileDrag,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if drag.paths.is_empty() {
            return;
        }
        let Some(pane) = self.panes.get(pane_id) else {
            return;
        };
        if drag.root.is_empty() {
            return;
        }
        let ssh = pane.kind == SessionKind::Ssh;
        let session = pane.session.clone();

        let line = dropped_path_line(
            drag.paths.as_slice(),
            drag.root.as_str(),
            drag.remote,
            shell_kind_for(ssh),
        );
        if line.is_empty() {
            return;
        }

        self.activate_pane(tab_id, pane_id, window, cx);
        if let Some(pane) = self.panes.get(pane_id) {
            pane.view.read(cx).focus(window);
        }
        session.write(line);
        cx.notify();
    }

    pub(super) fn build_file_rows(&self, remote: bool) -> Vec<FileListRow> {
        let mut rows = Vec::new();
        let visible = self.explorer_for(remote).visible_rows();
        let ordered = Rc::new(
            visible
                .iter()
                .map(|row| row.path.clone())
                .collect::<Vec<_>>(),
        );
        // One drag payload per frame, shared by every row that carries it.
        let drag_root = Rc::new(if remote {
            self.remote_tree.root.clone().unwrap_or_default()
        } else {
            self.fs
                .as_ref()
                .map(|fs| fs.root().to_string_lossy().into_owned())
                .unwrap_or_default()
        });
        let selected_paths: Rc<Vec<String>> = Rc::new(self.explorer_for(remote).selected_paths());
        let selection_label = (selected_paths.len() > 1)
            .then(|| format!("{} {}", selected_paths.len(), self.tr("items", "项")));
        let inline = self
            .inline_file_edit
            .as_ref()
            .filter(|edit| edit.remote == remote);
        let rename_path = inline.and_then(|edit| match &edit.action {
            InlineFileAction::Rename { path } => Some(path.as_str()),
            _ => None,
        });
        let new_edit = inline.filter(|edit| {
            matches!(
                edit.action,
                InlineFileAction::NewFile | InlineFileAction::NewDir
            )
        });
        let anchor = new_edit.and_then(|edit| edit.anchor.as_deref());
        let inline_row = |edit: &InlineFileEdit| FileListRow::InlineNew {
            parent: edit.parent.clone(),
            directory: matches!(edit.action, InlineFileAction::NewDir),
        };
        let mut inline_rendered = false;
        if let Some(edit) = new_edit
            && anchor.is_none()
        {
            rows.push(inline_row(edit));
            inline_rendered = true;
        }

        for row in visible {
            let editing = rename_path == Some(row.path.as_str());
            let explorer = self.explorer_for(remote);
            let custom_badge =
                explorer
                    .badge(&row.path, &row.name)
                    .map(|(label, color)| FileBadge {
                        label: label.to_string(),
                        color: color.unwrap_or(theme::accent()),
                        tooltip: None,
                    });
            let drag = if row.selected && !selected_paths.is_empty() {
                FileDrag {
                    remote,
                    root: drag_root.clone(),
                    paths: selected_paths.clone(),
                    label: selection_label.clone().unwrap_or_else(|| row.name.clone()),
                }
            } else {
                FileDrag {
                    remote,
                    root: drag_root.clone(),
                    paths: Rc::new(vec![row.path.clone()]),
                    label: row.name.clone(),
                }
            };
            rows.push(FileListRow::Tree {
                badge: custom_badge.or_else(|| self.git_badge(&row.path, row.kind.is_dir())),
                path: row.path.clone(),
                name: row.name,
                drag: Rc::new(drag),
                depth: row.depth,
                kind: row.kind,
                expanded: row.expanded,
                selected: row.selected,
                has_error: row.has_error,
                has_nested: row.has_nested,
                editing,
                ordered: ordered.clone(),
            });
            if let Some(edit) = new_edit
                && anchor == Some(row.path.as_str())
            {
                rows.push(inline_row(edit));
                inline_rendered = true;
            }
        }
        if let Some(edit) = new_edit
            && !inline_rendered
        {
            rows.push(inline_row(edit));
        }
        rows
    }

    pub(super) fn file_list_view(&self, remote: bool, cx: &mut Context<Self>) -> AnyElement {
        let rows = Rc::new(self.build_file_rows(remote));
        let count = rows.len();
        let scroll = if remote {
            self.remote_tree_scroll.clone()
        } else {
            self.file_tree_scroll.clone()
        };
        let processor = cx.processor(move |this, range: Range<usize>, _window, cx| {
            let mut items = Vec::with_capacity(range.len());
            for index in range {
                if let Some(row) = rows.get(index) {
                    items.push(this.file_list_row_element(row, remote, cx));
                } else {
                    items.push(div().h(px(24.0)).into_any_element());
                }
            }
            items
        });
        div()
            .id(if remote {
                "remote-file-list-wrap"
            } else {
                "file-list-wrap"
            })
            .relative()
            .flex_1()
            .min_h(px(0.0))
            .child(
                uniform_list(
                    if remote {
                        "remote-file-list"
                    } else {
                        "file-list"
                    },
                    count,
                    processor,
                )
                .size_full()
                .track_scroll(scroll),
            )
            .into_any_element()
    }

    pub(super) fn file_list_row_element(
        &self,
        row: &FileListRow,
        remote: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match row {
            FileListRow::InlineNew { parent, directory } => {
                self.inline_new_element(parent, *directory, cx)
            }
            FileListRow::Tree {
                path,
                name,
                depth,
                kind,
                expanded,
                selected,
                has_error,
                has_nested,
                badge,
                editing,
                ordered,
                drag,
            } => self.tree_row_element(
                path,
                name,
                *depth,
                *kind,
                *expanded,
                *selected,
                *has_error,
                *has_nested,
                badge.clone(),
                *editing,
                ordered.clone(),
                drag.clone(),
                remote,
                cx,
            ),
        }
    }

    pub(super) fn inline_new_element(
        &self,
        parent: &str,
        directory: bool,
        _cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(edit) = self.inline_file_edit.as_ref() else {
            return div().h(px(24.0)).into_any_element();
        };
        let depth = inline_parent_depth(parent);
        let icon = if directory { "▸" } else { "·" };
        div()
            .id("inline-new-file")
            .h(px(24.0))
            .pl(px(6.0 + depth as f32 * 12.0))
            .pr_2()
            .flex()
            .items_center()
            .gap_1()
            .child(
                div()
                    .w(px(12.0))
                    .text_xs()
                    .text_color(rgba(theme::muted()))
                    .child(icon),
            )
            .child(self.inline_edit_cell(edit.input.clone()))
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn tree_row_element(
        &self,
        path: &str,
        name: &str,
        depth: usize,
        kind: ExplorerKind,
        expanded: bool,
        selected: bool,
        has_error: bool,
        has_nested: bool,
        badge: Option<FileBadge>,
        editing: bool,
        ordered: Rc<Vec<String>>,
        drag: Rc<FileDrag>,
        remote: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let path = path.to_string();
        let path_for_menu = path.clone();
        let nested_path = path.clone();
        let select_path = path.clone();
        let ordered_for_click = ordered;
        let name = name.to_string();
        let is_dir = kind.is_dir();
        let icon = if is_dir || has_nested {
            if expanded { "▾" } else { "▸" }
        } else {
            "·"
        };
        let editing_input = editing
            .then(|| {
                self.inline_file_edit
                    .as_ref()
                    .filter(|edit| edit.remote == remote)
                    .map(|edit| edit.input.clone())
            })
            .flatten();
        let name_cell = match editing_input {
            Some(input) => self.inline_edit_cell(input),
            None => div()
                .flex_1()
                .overflow_hidden()
                .text_sm()
                .text_color(rgba(theme::text_secondary()))
                .child(name)
                .into_any_element(),
        };
        let drop_view = cx.entity().downgrade();
        let drop_target = path.clone();
        let row_id = if remote {
            format!("remote-file-{}", path)
        } else {
            format!("file-{}", path)
        };
        let nested_row_id = format!("{row_id}-nested");
        let badge_id = format!("{row_id}-badge");
        let badge_element: Option<AnyElement> = badge.as_ref().map(|badge| {
            let lines: Vec<String> = badge
                .tooltip
                .as_ref()
                .map(|text| text.lines().map(str::to_string).collect())
                .unwrap_or_default();
            let element = div()
                .id(SharedString::from(badge_id))
                .w(px(10.0))
                .text_xs()
                .text_color(rgba(badge.color))
                .child(badge.label.clone());
            if lines.is_empty() {
                element.into_any_element()
            } else {
                element
                    .tooltip(move |_window, cx| {
                        let lines = lines.clone();
                        cx.new(|_| TextTooltip { lines }).into()
                    })
                    .into_any_element()
            }
        });
        div()
            .id(SharedString::from(row_id))
            .h(px(24.0))
            .pl(px(6.0 + depth as f32 * 12.0))
            .pr_2()
            .flex()
            .items_center()
            .gap_1()
            .cursor_pointer()
            .when(selected, |this| this.bg(rgba(theme::selected())))
            .hover(|style| style.bg(rgba(theme::hover())))
            .when(!editing, |this| {
                this.on_drag((*drag).clone(), |drag, _, _, cx| {
                    cx.new(|_| FileDragGhost {
                        label: drag.label.clone(),
                    })
                })
                .on_drop::<FileDrag>(move |drag, window, cx| {
                    let copy = window.modifiers().control || window.modifiers().platform;
                    let _ = drop_view.update(cx, |this, cx| {
                        this.handle_file_drop(
                            drag.clone(),
                            Some(drop_target.clone()),
                            remote,
                            copy,
                            cx,
                        )
                    });
                })
            })
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    // An empty inline name is abandoned when the user reaches
                    // for another row's menu; a typed name still commits first
                    // so the menu acts on the result.
                    if !this.finish_inline_file_edit(window, cx) {
                        return;
                    }
                    window.focus(&this.files_focus);
                    if !this.explorer_for(remote).is_selected(&path_for_menu) {
                        this.explorer_mut(remote).select_only(&path_for_menu);
                    }
                    this.open_context_menu(
                        ContextMenuTarget::Files {
                            remote,
                            target: Some(path_for_menu.clone()),
                        },
                        f32::from(event.position.x),
                        f32::from(event.position.y),
                        window,
                        cx,
                    );
                }),
            )
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                if this.inline_file_edit.is_some() && editing {
                    return;
                }
                if !this.finish_inline_file_edit(window, cx) {
                    return;
                }
                window.focus(&this.files_focus);
                let (ctrl, shift) = match event {
                    ClickEvent::Mouse(event) => (
                        event.down.modifiers.control || event.down.modifiers.platform,
                        event.down.modifiers.shift,
                    ),
                    ClickEvent::Keyboard(_) => (false, false),
                };
                if shift {
                    let anchor = this
                        .explorer_for(remote)
                        .anchor_path()
                        .map(str::to_string)
                        .unwrap_or_else(|| select_path.clone());
                    this.explorer_mut(remote).select_range(
                        ordered_for_click.as_slice(),
                        &anchor,
                        &select_path,
                    );
                } else if ctrl {
                    this.explorer_mut(remote).toggle_selection(&select_path);
                } else {
                    this.explorer_mut(remote).select_only(&select_path);
                    if is_dir {
                        if remote {
                            this.toggle_remote_dir(&select_path, cx);
                        } else {
                            this.toggle_dir(&select_path);
                        }
                    } else if remote {
                        this.open_remote_path(&select_path, window, cx);
                    } else {
                        this.open_path(&select_path, window, cx);
                    }
                }
                cx.notify();
            }))
            .child({
                let icon_element = div()
                    .w(px(12.0))
                    .text_xs()
                    .text_color(rgba(if is_dir || has_nested {
                        theme::muted()
                    } else {
                        theme::dim()
                    }))
                    .child(icon);
                if has_nested && !is_dir {
                    icon_element
                        .id(SharedString::from(nested_row_id))
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _event, _window, cx| {
                            cx.stop_propagation();
                            this.toggle_nested_row(&nested_path, remote);
                            cx.notify();
                        }))
                        .into_any_element()
                } else {
                    icon_element.into_any_element()
                }
            })
            .when_some(badge_element, |this, badge| this.child(badge))
            .when(has_error, |this| {
                this.child(
                    div()
                        .w(px(10.0))
                        .text_xs()
                        .text_color(rgba(theme::danger()))
                        .child("!"),
                )
            })
            .child(name_cell)
            .into_any_element()
    }

    /// The Git decoration for one FILES row. Directories aggregate every
    /// descendant: the worst status wins, the color is dimmed to show that it
    /// is inherited, and the tooltip lists the status breakdown.
    pub(super) fn git_badge(&self, path: &str, is_dir: bool) -> Option<FileBadge> {
        let status = self.git_status.as_ref()?;
        if let Some(file) = status.files.iter().find(|file| file.path == path) {
            return Some(self.file_badge(file));
        }
        if !is_dir {
            return None;
        }
        let file = git_directory_badge(&status.files, path)?;
        let prefix = format!("{path}/");
        let mut counts: Vec<(&str, usize)> = Vec::new();
        for entry in status
            .files
            .iter()
            .filter(|entry| entry.path.starts_with(&prefix))
        {
            match counts.iter_mut().find(|(label, _)| *label == entry.label) {
                Some((_, count)) => *count += 1,
                None => counts.push((entry.label.as_str(), 1)),
            }
        }
        counts.sort_by_key(|(label, _)| git_label_rank(label));
        let breakdown = counts
            .iter()
            .map(|(label, count)| format!("{count} {}", self.git_status_name(label).to_lowercase()))
            .collect::<Vec<_>>()
            .join(" · ");
        Some(FileBadge {
            label: file.label.clone(),
            // Dimmed toward the panel so an aggregated directory status reads as
            // inherited rather than tracked for the directory itself.
            color: theme::blend(git_label_color(&file.label), theme::panel(), 0.35),
            tooltip: Some(breakdown),
        })
    }

    /// A file-level decoration with a tooltip describing the exact status.
    pub(super) fn file_badge(&self, file: &GitFile) -> FileBadge {
        let mut tooltip = self.git_status_name(&file.label);
        let qualifier = self.git_status_qualifier(file);
        if !qualifier.is_empty() {
            tooltip.push_str(" · ");
            tooltip.push_str(&qualifier);
        }
        if let Some(original) = &file.orig_path {
            tooltip.push('\n');
            tooltip.push_str(&self.tr("from", "来自"));
            tooltip.push(' ');
            tooltip.push_str(original);
        }
        tooltip.push('\n');
        tooltip.push_str(&file.path);
        FileBadge {
            label: file.label.clone(),
            color: git_label_color(&file.label),
            tooltip: Some(tooltip),
        }
    }

    pub(super) fn git_status_name(&self, label: &str) -> String {
        match label {
            "!" => self.tr("Conflict", "冲突"),
            "D" => self.tr("Deleted", "已删除"),
            "M" => self.tr("Modified", "已修改"),
            "T" => self.tr("Type changed", "类型变更"),
            "R" => self.tr("Renamed", "已重命名"),
            "C" => self.tr("Copied", "已复制"),
            "A" => self.tr("Added", "已添加"),
            "U" => self.tr("Untracked", "未跟踪"),
            "I" => self.tr("Ignored", "已忽略"),
            _ => self.tr("Changed", "已更改"),
        }
    }

    pub(super) fn git_status_qualifier(&self, file: &GitFile) -> String {
        // Untracked and conflicted resources have no meaningful index/worktree
        // split, so only report the qualifier when it adds information.
        if matches!(file.label.as_str(), "U" | "I" | "!") {
            return String::new();
        }
        match (file.staged, file.unstaged) {
            (true, true) => self.tr("staged + unstaged", "已暂存 + 未暂存"),
            (true, false) => self.tr("staged", "已暂存"),
            (false, true) => self.tr("unstaged", "未暂存"),
            (false, false) => String::new(),
        }
    }

    /// Header row shared by the local and remote FILES panels: the workspace
    /// root (elided in the middle when the dock is narrow) and a refresh
    /// button, so refreshing does not need the context menu.
    pub(super) fn files_header(
        &self,
        remote: bool,
        root: &str,
        width: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let prefix = if remote { "REMOTE " } else { "" };
        let budget = path_char_budget(width).saturating_sub(prefix.chars().count());
        let label = format!("{prefix}{}", elide_path(root, budget));
        let tooltip_text = root.to_string();
        let refresh_label = self.tr("Refresh", "刷新");
        div()
            .px_2()
            .py_1()
            .flex()
            .items_center()
            .gap_2()
            .border_b_1()
            .border_color(rgba(theme::border()))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    if !this.finish_inline_file_edit(window, cx) {
                        return;
                    }
                    this.open_context_menu(
                        ContextMenuTarget::Files {
                            remote,
                            target: None,
                        },
                        f32::from(event.position.x),
                        f32::from(event.position.y),
                        window,
                        cx,
                    );
                }),
            )
            .on_drop::<FileDrag>({
                let view = cx.entity().downgrade();
                move |drag, window, cx| {
                    let copy = window.modifiers().control || window.modifiers().platform;
                    let _ = view.update(cx, |this, cx| {
                        this.handle_file_drop(drag.clone(), None, remote, copy, cx)
                    });
                }
            })
            .child(
                div()
                    .id("files-header-path")
                    .flex_1()
                    .min_w(px(0.0))
                    .overflow_hidden()
                    .truncate()
                    .text_xs()
                    .text_color(rgba(if remote {
                        theme::info()
                    } else {
                        theme::faint()
                    }))
                    .tooltip(move |_window, cx| {
                        let lines = vec![tooltip_text.clone()];
                        cx.new(|_| TextTooltip { lines }).into()
                    })
                    .child(label),
            )
            .child(
                div()
                    .id(if remote {
                        "remote-files-refresh"
                    } else {
                        "files-refresh"
                    })
                    .flex_shrink_0()
                    .w(px(20.0))
                    .h(px(18.0))
                    .rounded_sm()
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .text_sm()
                    .text_color(rgba(theme::faint()))
                    .hover(|style| {
                        style
                            .bg(rgba(theme::hover()))
                            .text_color(rgba(theme::text()))
                    })
                    .tooltip(move |_window, cx| {
                        let lines = vec![refresh_label.clone()];
                        cx.new(|_| TextTooltip { lines }).into()
                    })
                    .on_click(cx.listener(move |this, _event, window, cx| {
                        if !this.finish_inline_file_edit(window, cx) {
                            return;
                        }
                        if remote {
                            this.reload_remote_tree(cx);
                        } else {
                            this.reload_tree();
                            cx.notify();
                        }
                    }))
                    .child("↻"),
            )
            .into_any_element()
    }

    pub(super) fn render_remote_files(&self, width: f32, cx: &mut Context<Self>) -> AnyElement {
        let Some(fs) = self.active_remote_ref() else {
            return div()
                .flex_1()
                .p_3()
                .text_xs()
                .text_color(rgba(theme::muted()))
                .child(self.tr("remote workspace is connecting…", "远程工作区连接中…"))
                .into_any_element();
        };
        let root = fs.root().to_string();
        div()
            .flex_1()
            .overflow_hidden()
            .flex()
            .flex_col()
            .child(self.files_header(true, &root, width, cx))
            .child(
                div()
                    .flex_1()
                    .overflow_hidden()
                    .flex()
                    .flex_col()
                    .track_focus(&self.files_focus)
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(|this, event: &MouseDownEvent, window, cx| {
                            cx.stop_propagation();
                            if !this.finish_inline_file_edit(window, cx) {
                                return;
                            }
                            this.open_context_menu(
                                ContextMenuTarget::Files {
                                    remote: true,
                                    target: None,
                                },
                                f32::from(event.position.x),
                                f32::from(event.position.y),
                                window,
                                cx,
                            );
                        }),
                    )
                    .child(self.file_list_view(true, cx))
                    .when(self.remote_tree.loading, |this| {
                        this.child(
                            div()
                                .p_2()
                                .text_xs()
                                .text_color(rgba(theme::muted()))
                                .child(self.tr("loading…", "加载中…")),
                        )
                    })
                    .when(self.remote_tree.error.is_some(), |this| {
                        this.child(
                            div()
                                .p_2()
                                .text_xs()
                                .text_color(rgba(theme::danger()))
                                .child(self.remote_tree.error.clone().unwrap_or_default()),
                        )
                    }),
            )
            .into_any_element()
    }

    pub(super) fn explorer_sort(&self) -> SortOrder {
        match self.settings.explorer.sort_order {
            ExplorerSortOrder::Default => SortOrder::Default,
            ExplorerSortOrder::Mixed => SortOrder::Mixed,
            ExplorerSortOrder::FilesFirst => SortOrder::FilesFirst,
            ExplorerSortOrder::Type => SortOrder::Type,
            ExplorerSortOrder::Modified => SortOrder::Modified,
        }
    }

    pub(super) fn move_conflict_modal(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(pending) = self.pending_move_conflict.as_ref() else {
            return div().into_any_element();
        };
        let count = pending.clipboard.paths.len();
        let target = pending.target_dir.clone();
        div()
            .absolute()
            .occlude()
            .top_0()
            .left_0()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(theme::overlay())
            .child(
                div()
                    .w(px(440.0))
                    .rounded_lg()
                    .bg(rgba(theme::panel()))
                    .border_1()
                    .border_color(rgba(theme::border_strong()))
                    .p_5()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .text_lg()
                            .font_weight(gpui::FontWeight::BOLD)
                            .child(self.tr("Name already exists", "名称已存在")),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(rgba(theme::text_secondary()))
                            .child(format!(
                                "{} {count} {} {}",
                                self.tr("Moving", "移动"),
                                self.tr("item(s) into", "个项目到"),
                                if target.is_empty() {
                                    self.tr("the workspace root", "工作区根目录")
                                } else {
                                    target.clone()
                                },
                            )),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgba(theme::muted()))
                            .child(if pending.remote {
                                self.tr(
                                    "Overwrite permanently deletes the existing remote entry. Keep both adds a copy suffix.",
                                    "覆盖会永久删除远程目标；保留两者会自动添加 copy 后缀。",
                                )
                            } else {
                                self.tr(
                                    "Overwrite replaces the existing entry (moved to the trash). Keep both adds a copy suffix.",
                                    "覆盖会把现有项目移入回收站；保留两者会自动添加 copy 后缀。",
                                )
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap_2()
                            .child(
                                div()
                                    .id("move-conflict-cancel")
                                    .px_3()
                                    .py_2()
                                    .rounded_md()
                                    .bg(rgba(theme::input_bg()))
                                    .border_1()
                                    .border_color(rgba(theme::border_soft()))
                                    .text_sm()
                                    .cursor_pointer()
                                    .on_click(cx.listener(|this, _event, _window, cx| {
                                        this.pending_move_conflict = None;
                                        cx.notify();
                                    }))
                                    .child(self.tr("Cancel", "取消")),
                            )
                            .child(
                                div()
                                    .id("move-conflict-keep")
                                    .px_3()
                                    .py_2()
                                    .rounded_md()
                                    .bg(rgba(theme::accent_bg()))
                                    .border_1()
                                    .border_color(rgba(theme::accent_border()))
                                    .text_sm()
                                    .text_color(rgba(theme::accent()))
                                    .cursor_pointer()
                                    .on_click(cx.listener(|this, _event, _window, cx| {
                                        this.resolve_move_conflict(false, cx);
                                    }))
                                    .child(self.tr("Keep both", "保留两者")),
                            )
                            .child(
                                div()
                                    .id("move-conflict-overwrite")
                                    .px_3()
                                    .py_2()
                                    .rounded_md()
                                    .bg(rgba(theme::danger_bg()))
                                    .border_1()
                                    .border_color(rgba(theme::danger_border()))
                                    .text_sm()
                                    .text_color(rgba(theme::danger_text()))
                                    .cursor_pointer()
                                    .on_click(cx.listener(|this, _event, _window, cx| {
                                        this.resolve_move_conflict(true, cx);
                                    }))
                                    .child(self.tr("Overwrite", "覆盖")),
                            ),
                    ),
            )
            .into_any_element()
    }
}

/// Rough character budget for the FILES header path at `width` logical px.
/// `text_xs` averages about 6.5 px per glyph; the header element also
/// truncates, so an overestimate only costs one more visible segment.
fn path_char_budget(width: f32) -> usize {
    // px_2 padding on both sides, the gap and the 20 px refresh button.
    let text_width = (width - 52.0).max(64.0);
    (text_width / 6.5).floor() as usize
}

/// Fit `path` into `max_chars` by dropping leading segments and marking the
/// cut with an ellipsis. The trailing segments name the workspace, so they
/// are the ones worth showing in a narrow dock; the full path stays in the
/// header tooltip.
fn elide_path(path: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    if path.chars().count() <= max_chars {
        return path.to_string();
    }
    let sep = if path.rfind('\\') > path.rfind('/') {
        '\\'
    } else {
        '/'
    };
    let mut kept = String::new();
    for part in path.split(sep).filter(|part| !part.is_empty()).rev() {
        let candidate = if kept.is_empty() {
            part.to_string()
        } else {
            format!("{part}{sep}{kept}")
        };
        // Two extra characters for the leading "…" and its separator.
        if !kept.is_empty() && candidate.chars().count() + 2 > max_chars {
            break;
        }
        kept = candidate;
    }
    if kept.is_empty() {
        kept = path.rsplit(sep).next().unwrap_or(path).to_string();
    }
    let result = format!("…{sep}{kept}");
    if result.chars().count() <= max_chars {
        return result;
    }
    if max_chars == 1 {
        return "…".to_string();
    }
    // Even the last segment does not fit: keep the tail of that segment so
    // the most specific part of the path remains readable.
    let skip = result.chars().count() + 1 - max_chars;
    format!("…{}", result.chars().skip(skip).collect::<String>())
}

/// Whether an SFTP move would replace an entry with the same name. A move
/// inside the same directory is a no-op and never a conflict.
fn remote_move_has_conflict(
    paths: &[String],
    target_dir: &str,
    existing: &HashSet<String>,
) -> bool {
    paths.iter().any(|source| {
        !source.is_empty()
            && parent_path(source) != target_dir
            && existing.contains(source.rsplit('/').next().unwrap_or(source))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_short_path_is_shown_unchanged() {
        assert_eq!(elide_path("/home/dev/project", 40), "/home/dev/project");
        assert_eq!(elide_path(r"C:\work\cob-deck", 40), r"C:\work\cob-deck");
    }

    #[test]
    fn a_long_path_keeps_its_trailing_segments() {
        let path = "/home/dev/projects/cob-deck/crates/cob-session/src";
        let elided = elide_path(path, 24);
        assert!(elided.chars().count() <= 24, "{elided}");
        assert!(elided.starts_with('…'));
        assert!(elided.ends_with("cob-session/src"), "{elided}");
        assert!(!elided.contains("/home/"), "{elided}");
    }

    #[test]
    fn a_windows_path_elides_on_backslashes_and_keeps_the_drive_out() {
        let path = r"C:\Users\dev\workspace\cob-deck\apps\desktop\src";
        let elided = elide_path(path, 28);
        assert!(elided.chars().count() <= 28, "{elided}");
        assert!(elided.starts_with(r"…\"), "{elided}");
        assert!(elided.ends_with(r"desktop\src"), "{elided}");
        assert!(!elided.contains("Users"), "{elided}");
    }

    #[test]
    fn a_single_long_segment_is_trimmed_from_the_front() {
        let name = format!("/{}", "a".repeat(200));
        let elided = elide_path(&name, 20);
        assert_eq!(elided.chars().count(), 20, "{elided}");
        assert!(elided.starts_with('…'));
        assert!(elided.ends_with('a'));
    }

    #[test]
    fn elision_handles_a_zero_budget() {
        assert_eq!(elide_path("/home/dev", 0), "");
        assert_eq!(elide_path("/home/dev", 1), "…");
    }

    #[test]
    fn a_remote_move_conflicts_only_with_a_different_existing_name() {
        let existing = ["notes.txt".to_string()].into_iter().collect();
        assert!(remote_move_has_conflict(
            &["docs/notes.txt".to_string()],
            "",
            &existing
        ));
        // Moving inside the same directory is a no-op, not a conflict.
        assert!(!remote_move_has_conflict(
            &["notes.txt".to_string()],
            "",
            &existing
        ));
        assert!(!remote_move_has_conflict(
            &["docs/other.txt".to_string()],
            "",
            &existing
        ));
        assert!(!remote_move_has_conflict(&[String::new()], "", &existing));
    }
}
