//! Workspaces: persistence, hot exit, switching and layout restore.
//!
//! Child module of `app`. Methods were moved out of `app.rs` mechanically and
//! still take `CobDeckApp`; they share the state defined in the parent module.

use super::*;

impl CobDeckApp {
    pub(super) fn persist_state(&mut self) {
        // Merge onto a fresh read: another local window shares this file, so a
        // whole-file write would erase its workspaces. Only this window's
        // changes since the baseline are applied.
        match self
            .workspaces
            .save_merging(&self.state_path, &self.workspaces_baseline)
        {
            Ok(()) => self.workspaces_baseline = self.workspaces.clone(),
            Err(error) => {
                self.error = Some(format!(
                    "cannot save workspace state at {}: {error}",
                    self.state_path.display()
                ));
            }
        }
    }

    /// Toggle ordinary terminal panes in one workspace's sidebar section. The
    /// choice is per workspace and persisted in `state.json`.
    pub(super) fn toggle_workspace_terminals(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(show) = self
            .workspaces
            .get(id)
            .map(|workspace| workspace.show_terminals)
        else {
            return;
        };
        if !self.workspaces.set_show_terminals(id, !show) {
            return;
        }
        self.persist_state();
        cx.notify();
    }

    pub(super) fn layouts_path(&self) -> PathBuf {
        self.state_path.with_file_name("layouts.json")
    }

    pub(super) fn persist_layouts(&mut self) {
        // Snapshot this window's previous view before applying the live
        // layouts; the diff against it decides which entries to write.
        let previous = self.stored_layouts.clone();
        let active_id = self.workspaces.active_id().map(str::to_string);
        if let Some(id) = active_id.as_deref() {
            if self.layout.tabs.is_empty() {
                self.stored_layouts.spaces.remove(id);
            } else {
                self.stored_layouts
                    .spaces
                    .insert(id.to_string(), snapshot_space(&self.layout, &self.panes));
            }
        }
        let hidden: Vec<(String, StoredSpace)> = self
            .spaces
            .iter()
            .filter(|(_, space)| !space.layout.tabs.is_empty())
            .map(|(id, space)| (id.clone(), snapshot_space(&space.layout, &space.panes)))
            .collect();
        for (id, space) in hidden {
            self.stored_layouts.spaces.insert(id, space);
        }
        // Merge only the entries this window changed over a fresh read, so a
        // second window's layouts (and unrelated workspaces) survive.
        let path = self.layouts_path();
        let mut merged = load_layout_store(&path);
        for (id, space) in &self.stored_layouts.spaces {
            if previous.spaces.get(id) != Some(space) {
                merged.spaces.insert(id.clone(), space.clone());
            }
        }
        for id in previous.spaces.keys() {
            if !self.stored_layouts.spaces.contains_key(id) {
                merged.spaces.remove(id);
            }
        }
        if let Err(error) = save_layout_store(&path, &merged) {
            self.error = Some(format!("cannot save layout: {error}"));
        }
    }

    /// Record the active workspace's open editors in memory. Does not write.
    pub(super) fn capture_active_editor_state(&mut self) {
        if let Some(id) = self.workspaces.active_id().map(str::to_string) {
            self.workspace_states.workspaces.insert(
                id,
                WorkspaceEditorState {
                    open: self
                        .editors
                        .iter()
                        .map(|file| StoredEditor {
                            path: file.path.clone(),
                            remote: file.remote.is_some(),
                            cursor: file.cursor,
                            preview: file.tab_preview,
                        })
                        .collect(),
                    active: self.active_editor,
                },
            );
        }
    }

    /// Write the editor state this window changed since it last flushed. A
    /// second local window shares `workspace-state.json`; writing the whole
    /// in-memory map would erase the entries it owns.
    pub(super) fn flush_workspace_states(&mut self) {
        let mut merged = load_workspace_states(&self.workspace_state_path);
        for (id, state) in &self.workspace_states.workspaces {
            if self.workspace_states_saved.workspaces.get(id) != Some(state) {
                merged.workspaces.insert(id.clone(), state.clone());
            }
        }
        for id in self.workspace_states_saved.workspaces.keys() {
            if !self.workspace_states.workspaces.contains_key(id) {
                merged.workspaces.remove(id);
            }
        }
        match save_workspace_states(&self.workspace_state_path, &merged) {
            Ok(()) => self.workspace_states_saved = self.workspace_states.clone(),
            Err(error) => self.error = Some(format!("cannot save workspace state: {error}")),
        }
    }

    pub(super) fn persist_workspace_state(&mut self) {
        self.capture_active_editor_state();
        self.flush_workspace_states();
    }

    /// Reopen the editors recorded for `id` when a workspace has no in-memory
    /// runtime (first launch, or a workspace that was closed). Remote tabs are
    /// skipped because their connection is established by the pane; they come
    /// back through the in-memory `SpaceRuntime` path instead.
    pub(super) fn restore_workspace_editors(&mut self, id: &str) {
        if !self.settings.editor.restore_open_editors || !self.editors.is_empty() {
            return;
        }
        let Some(state) = self.workspace_states.workspaces.get(id).cloned() else {
            return;
        };
        let Some(fs) = self.fs.as_ref() else {
            return;
        };
        for entry in state.open.iter().take(24) {
            if entry.remote {
                continue;
            }
            let Ok(content) = fs.read_file(&entry.path) else {
                continue;
            };
            let mut file = OpenFile::from_content(content);
            // The saved offset may fall inside a multi-byte character after the
            // file changed; slicing the buffer there would panic on render.
            file.cursor = editor_floor_char_boundary(&file.text, entry.cursor);
            file.tab_preview = entry.preview && self.settings.editor.preview_tabs;
            self.editors.push(file);
        }
        if !self.editors.is_empty() {
            self.active_editor = self
                .active_editor
                .min(state.active)
                .min(self.editors.len() - 1);
        }
        self.load_hot_exit_backups(id);
    }

    pub(super) fn hot_exit_dir(&self) -> PathBuf {
        self.state_path.with_file_name("backups")
    }

    pub(super) fn hot_exit_path(&self, workspace: &str) -> PathBuf {
        let safe: String = workspace
            .chars()
            .map(|ch| {
                if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                    ch
                } else {
                    '_'
                }
            })
            .collect();
        self.hot_exit_dir().join(format!("{safe}.json"))
    }

    /// Restore dirty buffers saved by `Drop`. A buffer whose file was deleted
    /// becomes orphaned; a changed file keeps the backup as a dirty buffer so
    /// the user can decide.
    pub(super) fn load_hot_exit_backups(&mut self, id: &str) {
        if !self.settings.editor.hot_exit {
            return;
        }
        let path = self.hot_exit_path(id);
        let Ok(text) = std::fs::read_to_string(&path) else {
            return;
        };
        let Ok(backup) = serde_json::from_str::<BackupFile>(&text) else {
            return;
        };
        let root = self.fs.as_ref().map(|fs| fs.root().to_path_buf());
        for entry in backup.entries {
            if entry.text == entry.original {
                continue;
            }
            let mut file = if let Some(index) = self
                .editors
                .iter()
                .position(|file| file.path == entry.path && file.remote.is_none())
            {
                self.editors.remove(index)
            } else {
                let Ok(content) = self
                    .fs
                    .as_ref()
                    .ok_or(())
                    .and_then(|fs| fs.read_file(&entry.path).map_err(|_| ()))
                else {
                    // The file is gone: keep the dirty text as an orphan.
                    let mut orphan = OpenFile {
                        id: next_open_file_id(),
                        path: entry.path.clone(),
                        abs_path: root
                            .as_ref()
                            .map(|root| root.join(&entry.path))
                            .unwrap_or_default(),
                        text: entry.text.clone(),
                        original: entry.original.clone(),
                        eol: entry.eol,
                        encoding: entry.encoding,
                        etag: entry.etag.clone(),
                        mtime: entry.mtime,
                        size: entry.size,
                        language: cob_fs::language_for(
                            Path::new(&entry.path)
                                .extension()
                                .and_then(|ext| ext.to_str())
                                .unwrap_or(""),
                        )
                        .to_string(),
                        binary: false,
                        image: false,
                        image_limit: None,
                        truncated: false,
                        read_only: false,
                        cursor: editor_floor_char_boundary(&entry.text, entry.cursor),
                        selection_anchor: None,
                        error: None,
                        conflict: None,
                        remote: None,
                        undo: Vec::new(),
                        redo: Vec::new(),
                        version: 0,
                        preview: false,
                        tab_preview: false,
                        external_change: None,
                        orphan: true,
                        image_zoom: None,
                        image_pan: Point::default(),
                        diff: None,
                        save_path: None,
                        saving: false,
                        close_after_save: false,
                    };
                    orphan.tab_preview = false;
                    self.editors.push(orphan);
                    continue;
                };
                OpenFile::from_content(content)
            };
            file.text = entry.text;
            file.original = entry.original;
            file.cursor = editor_floor_char_boundary(&file.text, entry.cursor);
            file.etag = entry.etag;
            file.mtime = entry.mtime;
            file.size = entry.size;
            file.encoding = entry.encoding;
            file.eol = entry.eol;
            file.orphan = !self
                .fs
                .as_ref()
                .is_some_and(|fs| fs.stat(&file.path).is_ok());
            file.tab_preview = false;
            self.editors.push(file);
        }
        if !self.editors.is_empty() {
            self.active_editor = self.active_editor.min(self.editors.len() - 1);
        }
    }

    /// Write hot-exit backups for every workspace, not just the active one:
    /// quitting with a second workspace stashed used to lose its dirty
    /// buffers without a trace.
    pub(super) fn write_hot_exit_backups(&self) {
        if !self.settings.editor.hot_exit {
            return;
        }
        if let Some(id) = self.workspaces.active_id() {
            write_backup_file(&self.hot_exit_path(id), &self.editors);
        }
        for (id, space) in &self.spaces {
            write_backup_file(&self.hot_exit_path(id), &space.editors);
        }
    }

    pub(super) fn restore_active_layout(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(id) = self.workspaces.active_id().map(str::to_string) else {
            return false;
        };
        let Some(stored) = self.stored_layouts.spaces.get(&id).cloned() else {
            return false;
        };
        self.restore_stored_layout(stored, window, cx)
    }

    pub(super) fn restore_stored_layout(
        &mut self,
        stored: StoredSpace,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if stored.layout.tabs.is_empty() {
            return false;
        }
        let mut leaf_ids = Vec::new();
        for tab in &stored.layout.tabs {
            for pane_id in tab.leaves() {
                if !leaf_ids.iter().any(|id| id == pane_id) {
                    leaf_ids.push(pane_id.to_string());
                }
            }
        }
        if leaf_ids.is_empty() {
            return false;
        }
        for pane_id in &leaf_ids {
            match stored.panes.get(pane_id) {
                // A local window must never resurrect an SSH pane: remote
                // panes now belong to their own window. Old layouts that
                // still contain one fall back to a fresh local tab.
                Some(pane) if pane.local && pane.ssh.is_none() => {}
                _ => return false,
            }
        }

        let mut panes: HashMap<String, PaneRuntime> = HashMap::new();
        let mut max_id = 0u64;
        for pane_id in &leaf_ids {
            let Some(pane) = stored.panes.get(pane_id) else {
                continue;
            };
            let cwd = self.shell_cwd(pane.cwd.clone());
            let config = SessionConfig {
                program: pane.program.clone(),
                args: pane.args.clone(),
                cwd: cwd.clone(),
                env: self.shell_env(),
                cols: 100,
                rows: 28,
                label: pane.title.clone(),
                starship: self.starship_launch(),
                palette: theme::terminal_palette(),
                ..SessionConfig::default()
            };
            match spawn_local(config) {
                Ok(handle) => {
                    let handle = Arc::new(handle);
                    let view = cx.new(|cx| TerminalView::new(handle.clone(), cx));
                    panes.insert(
                        pane_id.clone(),
                        PaneRuntime {
                            session: handle,
                            view,
                            title: pane.title.clone(),
                            kind: SessionKind::Local,
                            cwd,
                            program: pane.program.clone(),
                            args: pane.args.clone(),
                            ssh_control: None,
                            ssh_ip: None,
                            remote_fs: None,
                            remote_root: None,
                        },
                    );
                }
                Err(_) => {
                    for pane in panes.values() {
                        pane.session.kill();
                    }
                    return false;
                }
            }
            if let Some(digits) = pane_id.strip_prefix('p') {
                max_id = max_id.max(digits.parse::<u64>().unwrap_or(0));
            }
        }
        for tab in &stored.layout.tabs {
            if let Some(digits) = tab.id.strip_prefix('t') {
                max_id = max_id.max(digits.parse::<u64>().unwrap_or(0));
            }
            for split in tab.split_ids() {
                if let Some(digits) = split.strip_prefix('s') {
                    max_id = max_id.max(digits.parse::<u64>().unwrap_or(0));
                }
            }
        }
        self.next_id = max_id;
        self.layout = stored.layout;
        self.panes = panes;
        self.focus_pending = self.layout.active().and_then(|tab| tab.active_pane.clone());
        if let Some(pane_id) = self.focus_pending.clone() {
            if let Some(pane) = self.panes.get(&pane_id) {
                pane.view.read(cx).focus(window);
            }
        }
        true
    }

    pub(super) fn load_workspace_runtime(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if let Some(space) = self.spaces.remove(id) {
            self.layout = space.layout;
            self.panes = space.panes;
            self.editors = space.editors;
            self.active_editor = space
                .active_editor
                .min(self.editors.len().saturating_sub(1));
            return true;
        }
        if self.is_remote() {
            // Remote layouts are not replayed after a reconnect: every pane
            // needs a fresh authenticated connection, and the window itself
            // only exists because one is already open. A remote workspace
            // starts with one tab in `switch_workspace`.
            return false;
        }
        if let Some(stored) = self.stored_layouts.spaces.get(id).cloned() {
            return self.restore_stored_layout(stored, window, cx);
        }
        false
    }

    /// Open the local workspace for a normal local window, or after a remote
    /// restore is cancelled/fails. Kept in one place so the startup overlay
    /// and the ordinary constructor cannot drift apart.
    pub(super) fn initialize_local_session(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.restore_active_layout(window, cx) {
            self.spawn_local_tab(window, cx);
        }
        self.apply_font_size(cx);
        self.sync_workspace_fs(cx);
        if let Some(id) = self.workspaces.active_id().map(str::to_string) {
            self.restore_workspace_editors(&id);
        }
        self.seed_connections();
        self.persist_state();
        self.persist_layouts();
        self.scan_agents(cx);
        self.record_last_session();
    }

    pub(super) fn switch_workspace(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = id.to_string();
        // Choosing an existing workspace instead of the folder picker means
        // the connection that opened the window is no longer needed.
        self.discard_pending_remote_session();
        // Selecting a workspace always reveals its sessions; the chevron is
        // the one place that folds them back up.
        self.collapsed_workspaces.remove(&id);
        if self.workspaces.active_id() == Some(id.as_str()) {
            if self.layout.tabs.is_empty() && !self.load_workspace_runtime(&id, window, cx) {
                self.spawn_local_tab(window, cx);
            }
            if self.fs.is_none() && !self.is_remote() {
                self.sync_workspace_fs(cx);
            }
            if self.is_remote() {
                self.ensure_remote_workspace(cx);
            }
            return;
        }
        let Some(current) = self.workspaces.active_id().map(str::to_string) else {
            if self.workspaces.activate(&id) {
                self.layout = Layout::new();
                self.panes = HashMap::new();
                if !self.load_workspace_runtime(&id, window, cx) {
                    self.spawn_local_tab(window, cx);
                }
                self.sync_workspace_fs(cx);
                self.record_local_workspace();
                self.persist_state();
                self.persist_layouts();
                cx.notify();
            }
            return;
        };

        self.persist_layouts();
        self.persist_workspace_state();
        let layout = std::mem::take(&mut self.layout);
        let panes = std::mem::take(&mut self.panes);
        let editors = std::mem::take(&mut self.editors);
        let active_editor = std::mem::take(&mut self.active_editor);
        self.spaces.insert(
            current.clone(),
            SpaceRuntime {
                layout,
                panes,
                editors,
                active_editor,
            },
        );
        if !self.workspaces.activate(&id) {
            if let Some(space) = self.spaces.remove(&current) {
                self.layout = space.layout;
                self.panes = space.panes;
                self.editors = space.editors;
                self.active_editor = space.active_editor;
            }
            self.workspaces.activate(&current);
            return;
        }

        self.editors.clear();
        self.active_editor = 0;
        if !self.load_workspace_runtime(&id, window, cx) {
            self.layout = Layout::new();
            self.panes = HashMap::new();
        }
        if self.layout.tabs.is_empty() {
            self.spawn_local_tab(window, cx);
        } else {
            self.focus_pending = self.layout.active().and_then(|tab| tab.active_pane.clone());
            self.focus_active(window, cx);
        }
        self.error = None;
        self.sync_workspace_fs(cx);
        self.restore_workspace_editors(&id);
        self.record_local_workspace();
        self.apply_font_size(cx);
        self.persist_state();
        self.persist_layouts();
        self.scan_agents(cx);
        cx.notify();
    }

    pub(super) fn load_space(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.discard_pending_remote_session();
        self.editors.clear();
        self.active_editor = 0;
        if !self.load_workspace_runtime(id, window, cx) {
            self.layout = Layout::new();
            self.panes.clear();
        }
        if self.layout.tabs.is_empty() {
            self.spawn_local_tab(window, cx);
        } else {
            self.focus_pending = self.layout.active().and_then(|tab| tab.active_pane.clone());
            self.focus_active(window, cx);
        }
        self.apply_font_size(cx);
        self.sync_workspace_fs(cx);
        self.restore_workspace_editors(id);
    }

    pub(super) fn request_remove_workspace(&mut self, id: &str, cx: &mut Context<Self>) {
        self.pending_workspace_close = Some(id.to_string());
        cx.notify();
    }

    pub(super) fn confirm_remove_workspace(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.pending_workspace_close.take() else {
            return;
        };
        self.remove_workspace(&id, window, cx);
    }

    pub(super) fn remove_workspace(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let was_active = self.workspaces.active_id() == Some(id);
        // Closing a workspace kills its editors. Refuse while a buffer is
        // still unsaved rather than dropping the only copy.
        let editors = if was_active {
            &self.editors[..]
        } else {
            self.spaces
                .get(id)
                .map(|space| space.editors.as_slice())
                .unwrap_or(&[])
        };
        let dirty = editors.iter().any(|editor| editor.dirty());
        if dirty {
            self.error = Some(
                self.tr(
                    "Save or close the workspace's unsaved files before closing it.",
                    "关闭该工作区前，请先保存或关闭其中未保存的文件。",
                )
                .to_string(),
            );
            cx.notify();
            return;
        }
        // Its buffers are gone with it; the plaintext backup must go too.
        let _ = std::fs::remove_file(self.hot_exit_path(id));
        self.collapsed_workspaces.remove(id);
        self.stored_layouts.spaces.remove(id);
        self.workspace_states.workspaces.remove(id);
        if was_active {
            for pane in self.panes.values() {
                pane.session.kill();
            }
            self.panes.clear();
            self.layout = Layout::new();
        } else if let Some(space) = self.spaces.remove(id) {
            for pane in space.panes.values() {
                pane.session.kill();
            }
        }
        if self.workspaces.remove(id).is_none() {
            return;
        }
        if was_active {
            if let Some(next) = self.workspaces.active_id().map(str::to_string) {
                self.workspaces.activate(&next);
                self.load_space(&next, window, cx);
            } else {
                self.layout = Layout::new();
                self.panes.clear();
                self.editors.clear();
                self.active_editor = 0;
            }
        }
        self.sync_workspace_fs(cx);
        self.record_local_workspace();
        self.persist_state();
        self.persist_layouts();
        self.scan_agents(cx);
        cx.notify();
    }

    pub(super) fn open_workspace_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_remote() {
            self.open_remote_workspace_modal(window, cx);
            return;
        }
        let input = cx.new(|cx| TextField::new("", "D:\\src or ~/src", false, cx));
        input.read(cx).focus(window);
        self.workspace_input = Some(input);
        self.workspace_error = None;
        cx.notify();
    }

    pub(super) fn commit_workspace(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_remote() {
            self.commit_remote_workspace(window, cx);
            return;
        }
        let Some(input) = self.workspace_input.clone() else {
            return;
        };
        let raw = input.read(cx).value().trim().to_string();
        if raw.is_empty() {
            self.workspace_error = Some("Enter a folder path.".to_string());
            cx.notify();
            return;
        }
        let path = expand_tilde(&raw);
        let previous = self.workspaces.active_id().map(str::to_string);
        match self.workspaces.add_local(path) {
            Ok(workspace) => {
                if let Some(previous) = previous {
                    self.workspaces.activate(&previous);
                }
                self.workspace_input = None;
                self.workspace_error = None;
                self.switch_workspace(&workspace.id, window, cx);
            }
            Err(error) => {
                self.workspace_error = Some(error.to_string());
                cx.notify();
            }
        }
    }
}

/// Write one workspace's hot-exit backup atomically.
///
/// The file is written to a sibling temp file, flushed to disk and then
/// renamed, so a crash mid-write keeps the previous backup instead of
/// truncating it. An empty editor set removes the file: nothing to restore.
fn write_backup_file(path: &Path, editors: &[OpenFile]) {
    use std::io::Write;
    let entries: Vec<BackupEntry> = editors
        .iter()
        .filter(|file| file.dirty() && !file.binary && !file.read_only && file.remote.is_none())
        .map(|file| BackupEntry {
            path: file.path.clone(),
            text: file.text.clone(),
            original: file.original.clone(),
            etag: file.etag.clone(),
            mtime: file.mtime,
            size: file.size,
            cursor: file.cursor,
            encoding: file.encoding,
            eol: file.eol,
        })
        .collect();
    if entries.is_empty() {
        let _ = std::fs::remove_file(path);
        return;
    }
    let Ok(text) = serde_json::to_string_pretty(&BackupFile { entries }) else {
        return;
    };
    let Some(parent) = path.parent() else {
        return;
    };
    let _ = std::fs::create_dir_all(parent);
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let temp = path.with_file_name(format!(
        ".{}.{}.{}.tmp",
        path.file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default(),
        std::process::id(),
        COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let write = || -> std::io::Result<()> {
        let mut file = std::fs::File::create(&temp)?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        std::fs::rename(&temp, path)
    };
    if write().is_err() {
        let _ = std::fs::remove_file(&temp);
    }
}
