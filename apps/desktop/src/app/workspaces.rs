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

    /// Set or clear a workspace tag on any host. The active host uses the
    /// window's live set; a background host writes through its own state path
    /// so a later host switch sees the same label.
    pub(super) fn set_workspace_tag(
        &mut self,
        host_id: Option<&str>,
        id: &str,
        tag: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let background = host_id
            .filter(|host| self.active_host_id().as_deref() != Some(*host))
            .and_then(|host| self.hosts.get_mut(host));
        if let Some(slot) = background {
            if !slot.state.workspaces.set_tag(id, tag) {
                return;
            }
            match slot
                .state
                .workspaces
                .save_merging(&slot.state.state_path, &slot.state.workspaces_baseline)
            {
                Ok(()) => slot.state.workspaces_baseline = slot.state.workspaces.clone(),
                Err(error) => {
                    self.error = Some(format!(
                        "{}: {error}",
                        self.tr("cannot save workspace tag", "无法保存工作区标签")
                    ));
                }
            }
            cx.notify();
            return;
        }
        if self.workspaces.set_tag(id, tag) {
            self.persist_state();
            cx.notify();
        }
    }

    /// The workspace set of one host: the window's live set for the active
    /// host (and a local window), the stashed set for a background host.
    pub(super) fn workspaces_for_host(&self, host_id: Option<&str>) -> Option<&WorkspaceSet> {
        match host_id {
            Some(host) if self.active_host_id().as_deref() != Some(host) => {
                self.hosts.get(host).map(|slot| &slot.state.workspaces)
            }
            _ => Some(&self.workspaces),
        }
    }

    /// Run a sidebar edit on one host's workspace set and persist that host.
    /// The active host writes through the window's merge baseline; a
    /// background host writes its own `state.json` directly, exactly like a
    /// tag change.
    fn update_workspaces_on_host(
        &mut self,
        host_id: Option<&str>,
        update: impl FnOnce(&mut WorkspaceSet) -> bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let background = host_id.filter(|host| self.active_host_id().as_deref() != Some(*host));
        if let Some(host_id) = background {
            let Some(slot) = self.hosts.get_mut(host_id) else {
                return false;
            };
            if !update(&mut slot.state.workspaces) {
                return false;
            }
            match slot
                .state
                .workspaces
                .save_merging(&slot.state.state_path, &slot.state.workspaces_baseline)
            {
                Ok(()) => slot.state.workspaces_baseline = slot.state.workspaces.clone(),
                Err(error) => {
                    self.error = Some(format!(
                        "{}: {error}",
                        self.tr("cannot save workspace groups", "无法保存工作区分组")
                    ));
                }
            }
            cx.notify();
            return true;
        }
        if !update(&mut self.workspaces) {
            return false;
        }
        self.persist_state();
        cx.notify();
        true
    }

    /// Number of groups on one host, used to pick the default new name.
    pub(super) fn group_count_on(&self, host_id: Option<&str>) -> usize {
        self.workspaces_for_host(host_id)
            .map(|set| set.groups().len())
            .unwrap_or(0)
    }

    pub(super) fn group_is_collapsed_on(
        &self,
        host_id: Option<&str>,
        group_id: &str,
    ) -> Option<bool> {
        self.workspaces_for_host(host_id)
            .and_then(|set| set.group(group_id))
            .map(|group| group.collapsed)
    }

    /// Create an empty group on one host and open the rename field with its
    /// default name, so the user can type the real one straight away.
    pub(super) fn create_group_on_host(
        &mut self,
        host_id: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The default name stays English in both UI languages: a group is a
        // user-facing label the user usually renames, and a stable Latin
        // default avoids odd spacing next to CJK names.
        let name = format!("Group {}", self.group_count_on(host_id) + 1);
        let mut created = None;
        let changed = self.update_workspaces_on_host(
            host_id,
            |set| {
                created = Some(set.create_group(name.clone()));
                true
            },
            cx,
        );
        if changed && let Some(group) = created {
            self.begin_rename(
                RenameTarget::GroupName {
                    host: host_id.map(str::to_string),
                    id: group.id,
                },
                &group.name,
                window,
                cx,
            );
        }
    }

    pub(super) fn rename_group_on_host(
        &mut self,
        host_id: Option<&str>,
        group_id: &str,
        name: String,
        cx: &mut Context<Self>,
    ) {
        self.update_workspaces_on_host(host_id, |set| set.rename_group(group_id, name), cx);
    }

    pub(super) fn toggle_group_collapsed_on(
        &mut self,
        host_id: Option<&str>,
        group_id: &str,
        cx: &mut Context<Self>,
    ) {
        let collapsed = self
            .group_is_collapsed_on(host_id, group_id)
            .unwrap_or(false);
        self.update_workspaces_on_host(
            host_id,
            |set| set.set_group_collapsed(group_id, !collapsed),
            cx,
        );
    }

    /// Dissolve a group: members return to the top level in place and the
    /// group disappears. No workspace is removed, so there is no confirmation
    /// dialog.
    pub(super) fn dissolve_group_on_host(
        &mut self,
        host_id: Option<&str>,
        group_id: &str,
        cx: &mut Context<Self>,
    ) {
        self.update_workspaces_on_host(host_id, |set| set.dissolve_group(group_id), cx);
    }

    pub(super) fn move_workspace_into_group_on_host(
        &mut self,
        host_id: Option<&str>,
        workspace_id: &str,
        group_id: &str,
        cx: &mut Context<Self>,
    ) {
        self.update_workspaces_on_host(
            host_id,
            |set| set.move_workspace_into_group(workspace_id, group_id),
            cx,
        );
    }

    pub(super) fn move_workspace_to_top_level_on_host(
        &mut self,
        host_id: Option<&str>,
        workspace_id: &str,
        cx: &mut Context<Self>,
    ) {
        self.update_workspaces_on_host(
            host_id,
            |set| set.move_workspace_to_top_level(workspace_id),
            cx,
        );
    }

    /// Reorder a group among the other groups of the same host.
    pub(super) fn move_group_on_host(
        &mut self,
        host_id: Option<&str>,
        group_id: &str,
        target_group_id: &str,
        after_target: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        self.update_workspaces_on_host(
            host_id,
            |set| set.move_group(group_id, target_group_id, after_target),
            cx,
        )
    }

    /// Attach the workspace the modal just created to the group its menu
    /// opened from. Does nothing when the modal was opened from a normal
    /// entry point (the marker is only set by `request_new_workspace_in_group`
    /// and carried through a host reconnect).
    pub(super) fn attach_new_workspace_to_group(
        &mut self,
        workspace_id: &str,
        cx: &mut Context<Self>,
    ) {
        let Some((host, group_id)) = self.pending_workspace_group.take() else {
            return;
        };
        self.move_workspace_into_group_on_host(host.as_deref(), workspace_id, &group_id, cx);
    }

    /// Drop a marker that belonged to a cancelled new-workspace dialog.
    pub(super) fn clear_pending_workspace_group(&mut self) {
        self.pending_workspace_group = None;
    }

    /// Record the live layouts in memory and schedule a debounced write.
    ///
    /// `layouts.json` is a full read + serialize + `fsync` write (2.3-3.6 ms
    /// warm, 155 ms on a cold cache), and a tab switch or split used to pay
    /// for it on the UI thread every time. The snapshot is taken here; the
    /// write lands after a short quiet period so a burst of layout changes
    /// costs one write. `flush_layouts` writes immediately when the process
    /// cannot wait (exit, workspace deletion).
    pub(super) fn persist_layouts(&mut self, cx: &mut Context<Self>) {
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
        if self.stored_layouts.spaces == self.layouts_flushed.spaces {
            return;
        }
        self.layouts_write_generation = self.layouts_write_generation.wrapping_add(1);
        let generation = self.layouts_write_generation;
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(250))
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.layouts_write_generation == generation {
                    this.flush_layouts();
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Write the layout store now. Merge only the entries this window changed
    /// over a fresh read, so a second window's layouts (and unrelated
    /// workspaces) survive.
    pub(super) fn flush_layouts(&mut self) {
        // Diff against what this window last wrote, not against the previous
        // call: several debounced snapshots may have accumulated since then.
        let previous = self.layouts_flushed.clone();
        if self.stored_layouts.spaces == previous.spaces {
            return;
        }
        let merged = merge_layout_changes(
            load_layout_store(&self.state_path),
            &previous,
            &self.stored_layouts,
        );
        match save_layout_store(&self.state_path, &merged) {
            Ok(()) => self.layouts_flushed = self.stored_layouts.clone(),
            Err(error) => {
                self.error = Some(format!(
                    "{}: {error}",
                    self.tr("cannot save layout", "无法保存布局")
                ))
            }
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
            Err(error) => {
                self.error = Some(format!(
                    "{}: {error}",
                    self.tr("cannot save workspace state", "无法保存工作区状态")
                ))
            }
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
        let Some(service) = self.files_service() else {
            return;
        };
        // The stored active index refers to `state.open`; entries that fail to
        // load are skipped, so an index alone can point at the wrong file.
        let active_path = state.open.get(state.active).map(|entry| entry.path.clone());
        for entry in state.open.iter().take(24) {
            if entry.remote {
                continue;
            }
            // Restoring at startup is local-only; a pending SFTP read would
            // mean the remote tab is reconnected through the pane instead.
            let Some(Ok(file)) = service.read_file(&entry.path).into_ready() else {
                continue;
            };
            let mut file = OpenFile::from_content(file.content);
            // The saved offset may fall inside a multi-byte character after the
            // file changed; slicing the buffer there would panic on render.
            file.cursor = editor_floor_char_boundary(&file.text, entry.cursor);
            // Preview tabs are fixed off now; a tab saved as a preview from an
            // older build reopens as a normal tab.
            self.editors.push(file);
        }
        if !self.editors.is_empty() {
            self.active_editor = active_path
                .and_then(|path| self.editors.iter().position(|file| file.path == path))
                .unwrap_or_else(|| state.active.min(self.editors.len() - 1));
        }
        self.load_hot_exit_backups(id);
    }

    pub(super) fn hot_exit_path(&self, workspace: &str) -> PathBuf {
        crate::storage::backup(&self.state_path, workspace)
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
        let service = self.files_service();
        let root = service
            .as_ref()
            .filter(|service| !service.is_remote())
            .map(|service| service.root_path());
        for entry in backup.entries {
            let read_file = |path: &str| {
                service
                    .as_ref()
                    .and_then(|service| service.read_file(path).into_ready())
                    .and_then(Result::ok)
                    .map(|file| file.content)
            };
            let exists = |path: &str| {
                service.as_ref().is_some_and(|service| {
                    matches!(service.exists(path).into_ready(), Some(Ok(true)))
                })
            };
            restore_backup_entry(&mut self.editors, entry, root.as_deref(), read_file, exists);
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
                palette: self.theme.terminal(),
                agents: Some(resolve_registry(
                    &self.settings.agents,
                    &self.settings.disabled_agents,
                )),
                process_poll: self.process_poll(),
                ..SessionConfig::default()
            };
            match spawn_local(config) {
                Ok(handle) => {
                    let handle = Arc::new(handle);
                    handle.set_frame_interval(crate::gpu::frame_interval());
                    let search_placeholder = self.tr("search…", "搜索…");
                    let history = self.command_history.clone();
                    let config = TerminalConfig {
                        history,
                        search_placeholder: search_placeholder.into(),
                        restart_on_enter: false,
                        shortcut: None,
                    };
                    let view = cx.new(|cx| TerminalView::new(handle.clone(), config, cx));
                    let subscription = self.subscribe_terminal_events(pane_id, &view, cx);
                    panes.insert(
                        pane_id.clone(),
                        PaneRuntime {
                            session: handle,
                            view,
                            subscription: Some(subscription),
                            title: pane.title.clone(),
                            kind: SessionKind::Local,
                            cwd,
                            program: pane.program.clone(),
                            args: pane.args.clone(),
                            ssh_control: None,
                            ssh_ip: None,
                            remote_fs: None,
                            remote_root: None,
                            visible: false,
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
        }
        self.layout = stored.layout;
        self.panes = panes;
        self.focus_pending = self.layout.active().and_then(|tab| tab.active_pane.clone());
        if let Some(pane_id) = self.focus_pending.clone() {
            if let Some(pane) = self.panes.get(&pane_id) {
                let focus = pane.view.read(cx).focus_handle().clone();
                window.focus(&focus, cx);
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
            space.install(self);
            self.active_editor = self.active_editor.min(self.editors.len().saturating_sub(1));
            if self.is_remote() {
                // The workspace kept its layout and editors across a host
                // reconnect, but its panes need fresh connections.
                self.start_missing_remote_panes(id, cx);
            }
            return true;
        }
        if self.is_remote() {
            // No live space for this workspace: after a restart or a host
            // reconnect only the stored layout remains. Replay it and open one
            // connection per pane. A live space is installed above and keeps
            // its running shells.
            return self.restore_remote_workspace_layout(id, cx);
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
        self.persist_layouts(cx);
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
        // An editor load started in the previous workspace must not add a tab
        // to the new one when it completes.
        self.editor_open_seq = self.editor_open_seq.wrapping_add(1);
        // Choosing an existing workspace instead of the folder picker means
        // the connection that opened the window is no longer needed.
        self.discard_pending_remote_session();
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
        // An SFTP failure from the workspace being left must not follow the
        // user into the next one as a stale sidebar banner.
        self.clear_remote_fs_error();
        self.reset_editor_drawer();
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
                self.persist_layouts(cx);
                cx.notify();
            }
            return;
        };

        self.persist_layouts(cx);
        self.persist_workspace_state();
        let space = SpaceRuntime::take_active(self);
        self.spaces.insert(current.clone(), space);
        if !self.workspaces.activate(&id) {
            if let Some(space) = self.spaces.remove(&current) {
                space.install(self);
            }
            self.workspaces.activate(&current);
            return;
        }

        self.editors.clear();
        self.active_editor = 0;
        self.reset_file_operation_state(cx);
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
        self.persist_layouts(cx);
        self.scan_agents(cx);
        cx.notify();
    }

    /// The sidebar's attention counter only switches workspaces: a workspace
    /// can hold several waiting sessions, and jumping into one of them would
    /// be arbitrary. Cycles through the workspaces that need attention.
    pub(super) fn switch_to_next_attention_workspace(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The header total is cross-host, so the click walks every host's
        // workspaces in sidebar order and opens the next one that needs
        // attention, switching hosts when necessary.
        let mut candidates: Vec<(String, String)> = Vec::new();
        for host in self.host_summaries() {
            let host_id = host.identity.id();
            for summary in &host.workspaces {
                if summary.attention > 0 {
                    candidates.push((host_id.clone(), summary.id.clone()));
                }
            }
        }
        if candidates.is_empty() {
            return;
        }
        let active_host = self.active_host_id();
        let active_workspace = self.workspaces.active_id().map(str::to_string);
        let current = candidates.iter().position(|(host, workspace)| {
            Some(host.as_str()) == active_host.as_deref()
                && Some(workspace.as_str()) == active_workspace.as_deref()
        });
        let next = match current {
            Some(index) => (index + 1) % candidates.len(),
            None => 0,
        };
        let (host, workspace) = candidates[next].clone();
        if Some(host.as_str()) == active_host.as_deref()
            && Some(workspace.as_str()) == active_workspace.as_deref()
        {
            return;
        }
        self.open_workspace_on_host(&host, &workspace, window, cx);
    }

    pub(super) fn load_space(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.discard_pending_remote_session();
        self.editors.clear();
        self.active_editor = 0;
        self.reset_file_operation_state(cx);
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

    /// Ask before closing a workspace. `host` names the owning host in a
    /// multi-host window; `None` is a local window or the active host.
    pub(super) fn request_remove_workspace(
        &mut self,
        host: Option<String>,
        id: &str,
        cx: &mut Context<Self>,
    ) {
        self.pending_workspace_close = Some(PendingWorkspaceClose {
            host,
            id: id.to_string(),
        });
        cx.notify();
    }

    pub(super) fn confirm_remove_workspace(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pending) = self.pending_workspace_close.take() else {
            return;
        };
        if let Some(host) = pending.host
            && self.active_host_id().as_deref() != Some(host.as_str())
        {
            self.remove_background_workspace(&host, &pending.id, cx);
            return;
        }
        self.remove_workspace(&pending.id, window, cx);
    }

    /// Close a workspace that belongs to a host that is not active. Its live
    /// runtime is in that host's `spaces`; the three stores are written
    /// directly so the background host keeps its own debounce state.
    fn remove_background_workspace(&mut self, host_id: &str, id: &str, cx: &mut Context<Self>) {
        let Some(slot) = self.hosts.get_mut(host_id) else {
            return;
        };
        let dirty = slot
            .state
            .spaces
            .get(id)
            .map(|space| space.editors.iter().any(|editor| editor.dirty()))
            .unwrap_or(false);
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
        if let Some(space) = slot.state.spaces.remove(id) {
            for pane in space.panes.values() {
                pane.session.kill();
            }
        }
        let _ = std::fs::remove_file(storage::backup(&slot.state.state_path, id));
        slot.state.stored_layouts.spaces.remove(id);
        slot.state.workspace_states.workspaces.remove(id);
        let _ = slot.state.workspaces.remove(id);
        let _ = slot
            .state
            .workspaces
            .save_merging(&slot.state.state_path, &slot.state.workspaces_baseline);
        slot.state.workspaces_baseline = slot.state.workspaces.clone();
        let _ = save_layout_store(&slot.state.state_path, &slot.state.stored_layouts);
        slot.state.layouts_flushed = slot.state.stored_layouts.clone();
        let _ = save_workspace_states(
            &slot.state.workspace_state_path,
            &slot.state.workspace_states,
        );
        slot.state.workspace_states_saved = slot.state.workspace_states.clone();
        self.record_last_session();
        cx.notify();
    }

    /// Toggle the plain-terminal rows of a workspace on any host.
    pub(super) fn toggle_workspace_terminals_on(
        &mut self,
        host_id: Option<&str>,
        id: &str,
        cx: &mut Context<Self>,
    ) {
        let background = host_id
            .filter(|host| self.active_host_id().as_deref() != Some(*host))
            .and_then(|host| self.hosts.get_mut(host));
        if let Some(slot) = background {
            let Some(show) = slot
                .state
                .workspaces
                .get(id)
                .map(|workspace| workspace.show_terminals)
            else {
                return;
            };
            if slot.state.workspaces.set_show_terminals(id, !show) {
                let _ = slot
                    .state
                    .workspaces
                    .save_merging(&slot.state.state_path, &slot.state.workspaces_baseline);
                slot.state.workspaces_baseline = slot.state.workspaces.clone();
                cx.notify();
            }
            return;
        }
        self.toggle_workspace_terminals(id, cx);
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
                self.reset_file_operation_state(cx);
            }
        }
        self.sync_workspace_fs(cx);
        self.record_local_workspace();
        self.persist_state();
        self.persist_layouts(cx);
        // The workspace is gone; do not let its layout resurrect after a crash
        // inside the debounce window.
        self.flush_layouts();
        self.scan_agents(cx);
        cx.notify();
    }

    pub(super) fn open_workspace_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_remote() {
            self.open_remote_workspace_modal(window, cx);
            return;
        }
        let input = cx.new(|cx| TextField::new("", "D:\\src or ~/src", false, cx));
        let focus = input.read(cx).focus_handle().clone();
        window.focus(&focus, cx);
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
            self.workspace_error = Some(
                self.tr("Enter a folder path.", "请输入文件夹路径。")
                    .to_string(),
            );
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
                self.attach_new_workspace_to_group(&workspace.id, cx);
                self.switch_workspace(&workspace.id, window, cx);
            }
            Err(error) => {
                self.workspace_error = Some(error.to_string());
                cx.notify();
            }
        }
    }

    /// Open the workspace rooted at this pane's live directory, or switch to
    /// it when it is already open.
    ///
    /// A local shell reports its cwd from the OS (a manual `cd` counts;
    /// PowerShell keeps its location in the runspace and its injected prompt
    /// reports it over OSC, so `cd` counts there too); an SSH pane asks its own
    /// control channel, exactly like a split does.
    ///
    /// Clicking while the shell already sits in the active workspace is a
    /// no-op. Any other directory becomes the active workspace: an existing
    /// entry is switched to rather than duplicated, otherwise it is created
    /// and then entered. That makes the button idempotent.
    pub(super) fn open_workspace_at_pane(
        &mut self,
        pane_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(pane) = self.panes.get(pane_id) else {
            return;
        };
        if self.is_remote() {
            let Some(control) = pane.ssh_control.clone() else {
                return;
            };
            let host_id = self.active_host_id();
            // The probe is a remote exec channel, so it runs on the SSH
            // runtime, never on GPUI's foreground executor: `tokio::time`
            // panics there ("no reactor running"), and that panic aborts the
            // whole app. The answer comes back through a channel, like the
            // split path. Both call sites use the same bounded helper so their
            // timeouts cannot drift apart.
            let (probe_tx, probe_rx) = async_channel::bounded(1);
            runtime::runtime().spawn(async move {
                let probed = super::remote::probe_remote_shell_cwd(&control).await;
                let _ = probe_tx.send(probed).await;
            });
            cx.spawn_in(window, async move |this, cx| {
                let Ok(root) = probe_rx.recv().await else {
                    return;
                };
                let Some(root) = root else {
                    log::warn!(
                        "remote quick-open: could not read the pane shell's cwd; \
                         refusing to fall back to the workspace root"
                    );
                    let _ = this.update_in(cx, |this, _window, cx| {
                        if this.active_host_id() != host_id {
                            return;
                        }
                        this.error = Some(
                            this.tr(
                                "Could not read this SSH pane's current directory. \
                                 Check that the remote shell is still running and try again.",
                                "无法读取该 SSH 窗格的当前目录。请确认远端 shell 仍在运行后重试。",
                            )
                            .to_string(),
                        );
                        cx.notify();
                    });
                    return;
                };
                let _ = this.update_in(cx, |this, window, cx| {
                    // A host switch while the probe ran must not add this
                    // folder to another host's workspace list.
                    if this.active_host_id() != host_id {
                        return;
                    }
                    this.open_remote_workspace_at(root, window, cx);
                });
            })
            .detach();
            return;
        }
        // The spawn directory is the fallback for platforms that cannot report
        // a live cwd (macOS local panes), exactly like a split.
        let cwd = pane.session.current_dir().or_else(|| pane.cwd.clone());
        let Some(cwd) = cwd else {
            return;
        };
        let existing = self
            .workspaces
            .find_local(&cwd)
            .map(|workspace| workspace.id.clone());
        match workspace_action(existing, self.workspaces.active_id()) {
            WorkspaceAction::Noop => {}
            WorkspaceAction::Switch(id) => self.switch_workspace(&id, window, cx),
            WorkspaceAction::Create => {
                let previous = self.workspaces.active_id().map(str::to_string);
                match self.workspaces.add_local(cwd) {
                    Ok(workspace) => {
                        // `add_local` activates the new workspace; restore the
                        // previous one so `switch_workspace` runs its full
                        // transition.
                        if let Some(previous) = previous {
                            self.workspaces.activate(&previous);
                        }
                        self.switch_workspace(&workspace.id, window, cx);
                    }
                    Err(error) => {
                        self.error = Some(error.to_string());
                        cx.notify();
                    }
                }
            }
        }
    }

    /// Add and switch to a remote workspace root discovered from a pane.
    /// Separate from [`open_workspace_at_pane`] because the probe completes
    /// after the click (see the `spawn_in` above).
    fn open_remote_workspace_at(
        &mut self,
        root: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let existing = self
            .workspaces
            .find_remote(&root)
            .map(|workspace| workspace.id.clone());
        match workspace_action(existing, self.workspaces.active_id()) {
            WorkspaceAction::Noop => {}
            WorkspaceAction::Switch(id) => self.switch_workspace(&id, window, cx),
            WorkspaceAction::Create => {
                let previous = self.workspaces.active_id().map(str::to_string);
                match self.workspaces.add_remote(root) {
                    Ok(workspace) => {
                        if let Some(previous) = previous {
                            self.workspaces.activate(&previous);
                        }
                        self.switch_workspace(&workspace.id, window, cx);
                    }
                    Err(error) => {
                        self.error = Some(error.to_string());
                        cx.notify();
                    }
                }
            }
        }
    }
}

/// What the pane header's "open this folder as a workspace" button does.
#[derive(Clone, Debug, PartialEq, Eq)]
enum WorkspaceAction {
    /// The folder is already the active workspace: nothing to do.
    Noop,
    /// An open workspace has this root: switch to it.
    Switch(String),
    /// No workspace has this root: add it, then switch.
    Create,
}

/// Decide the button's action from the workspace already rooted at the
/// shell's live directory and the workspace that is currently active.
///
/// Kept pure so the idempotent rule is testable: the same folder never
/// appears twice in the workspace list, and clicking while the shell already
/// sits at its workspace root does nothing.
fn workspace_action(existing: Option<String>, active_id: Option<&str>) -> WorkspaceAction {
    match existing {
        Some(id) if Some(id.as_str()) == active_id => WorkspaceAction::Noop,
        Some(id) => WorkspaceAction::Switch(id),
        None => WorkspaceAction::Create,
    }
}

/// Write one workspace's hot-exit backup atomically.
///
/// The file is written to a sibling temp file, flushed to disk and then
/// renamed, so a crash mid-write keeps the previous backup instead of
/// truncating it. An empty editor set removes the file: nothing to restore.
pub(super) fn write_backup_file(path: &Path, editors: &[OpenFile]) {
    let entries = backup_entries(editors);
    if entries.is_empty() {
        let _ = std::fs::remove_file(path);
        return;
    }
    let Ok(text) = serde_json::to_string_pretty(&BackupFile { entries }) else {
        return;
    };
    let _ = write_atomic(path, &text);
}

/// The buffers a hot-exit file must carry: a dirty local text tab. Binary,
/// read-only and remote tabs cannot be replayed into an editor after a
/// restart, so they are deliberately left out.
fn backup_entries(editors: &[OpenFile]) -> Vec<BackupEntry> {
    editors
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
        .collect()
}

/// Merge one saved buffer into the open tabs.
///
/// A tab that was already open before the restart is replaced in place, so the
/// tab bar keeps its order and `active_editor` still points at the same file.
/// A file that no longer exists is restored as an orphan that keeps the dirty
/// text; a file that changed on disk is restored as a dirty tab against the
/// saved original, so the user decides which side to keep.
fn restore_backup_entry(
    editors: &mut Vec<OpenFile>,
    entry: BackupEntry,
    root: Option<&Path>,
    read_file: impl FnOnce(&str) -> Option<FileContent>,
    exists: impl FnOnce(&str) -> bool,
) {
    if entry.text == entry.original {
        return;
    }
    let existing = editors
        .iter()
        .position(|file| file.path == entry.path && file.remote.is_none());
    let insert_at = existing.unwrap_or(editors.len());
    let mut file = if let Some(index) = existing {
        editors.remove(index)
    } else {
        let Some(content) = read_file(&entry.path) else {
            editors.insert(
                insert_at.min(editors.len()),
                orphan_from_backup(entry, root),
            );
            return;
        };
        OpenFile::from_content(content)
    };
    file.restore_buffer(entry.text, entry.original);
    file.cursor = editor_floor_char_boundary(&file.text, entry.cursor);
    file.etag = entry.etag;
    file.mtime = entry.mtime;
    file.size = entry.size;
    file.encoding = entry.encoding;
    file.eol = entry.eol;
    file.orphan = !exists(&file.path);
    file.tab_preview = false;
    editors.insert(insert_at.min(editors.len()), file);
}

/// A tab whose file was deleted while the app was closed. The backup text is
/// the only copy left, so it is kept verbatim with `orphan` set.
fn orphan_from_backup(entry: BackupEntry, root: Option<&Path>) -> OpenFile {
    OpenFile {
        id: next_open_file_id(),
        path: entry.path.clone(),
        abs_path: root.map(|root| root.join(&entry.path)).unwrap_or_default(),
        text: entry.text.clone(),
        original: entry.original.clone(),
        // The backup only exists because the two differed; keep the flag in
        // step with them instead of trusting a constant.
        dirty: entry.text != entry.original,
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
    }
}

/// Apply this window's layout changes since `previous` onto `merged`, which
/// was just read from disk. Entries this window did not touch are left alone,
/// so another window's workspaces survive the write; entries this window
/// dropped are removed only when the previous snapshot had them.
pub(super) fn merge_layout_changes(
    mut merged: LayoutStore,
    previous: &LayoutStore,
    current: &LayoutStore,
) -> LayoutStore {
    for (id, space) in &current.spaces {
        if previous.spaces.get(id) != Some(space) {
            merged.spaces.insert(id.clone(), space.clone());
        }
    }
    for id in previous.spaces.keys() {
        if !current.spaces.contains_key(id) {
            merged.spaces.remove(id);
        }
    }
    merged
}

#[cfg(test)]
mod tests {
    use super::*;

    fn space_with_tab(id: &str) -> StoredSpace {
        let mut layout = Layout::new();
        layout.add_tab(TabLayout::new(
            format!("t-{id}"),
            "shell",
            format!("p-{id}"),
        ));
        StoredSpace {
            layout,
            panes: HashMap::new(),
        }
    }

    #[test]
    fn the_pane_quick_open_switches_to_an_open_workspace_and_never_duplicates_it() {
        let action = |existing: Option<&str>, active: Option<&str>| {
            workspace_action(existing.map(str::to_string), active)
        };
        // The shell sits at its own workspace root: idempotent no-op.
        assert_eq!(action(Some("w1"), Some("w1")), WorkspaceAction::Noop);
        // The directory is already open as another workspace: switch to it.
        assert_eq!(
            action(Some("w1"), Some("w2")),
            WorkspaceAction::Switch("w1".to_string())
        );
        // A directory no workspace covers: create and enter it.
        assert_eq!(action(None, Some("w1")), WorkspaceAction::Create);
        assert_eq!(action(None, None), WorkspaceAction::Create);
    }

    #[test]
    fn a_debounced_layout_write_merges_other_windows_and_its_own_removals() {
        let previous = LayoutStore {
            version: 1,
            spaces: HashMap::from([
                ("a".to_string(), space_with_tab("a")),
                ("removed".to_string(), space_with_tab("removed")),
            ]),
        };
        let current = LayoutStore {
            version: 1,
            spaces: HashMap::from([
                ("a".to_string(), space_with_tab("a2")),
                ("added".to_string(), space_with_tab("added")),
            ]),
        };
        // Another window wrote `other-window` while this one was debouncing.
        let on_disk = LayoutStore {
            version: 1,
            spaces: HashMap::from([
                ("a".to_string(), space_with_tab("a")),
                ("removed".to_string(), space_with_tab("removed")),
                ("other-window".to_string(), space_with_tab("other")),
            ]),
        };

        let merged = merge_layout_changes(on_disk, &previous, &current);
        assert_eq!(merged.spaces.get("a"), current.spaces.get("a"));
        assert!(merged.spaces.contains_key("added"));
        assert!(!merged.spaces.contains_key("removed"));
        assert!(merged.spaces.contains_key("other-window"));
    }

    fn content(path: &str, text: &str) -> FileContent {
        FileContent {
            path: path.to_string(),
            abs_path: PathBuf::from(path),
            root: None,
            text: text.to_string(),
            etag: String::new(),
            mtime: 0,
            size: text.len() as u64,
            language: "text".to_string(),
            binary: false,
            image: false,
            truncated: false,
            line_count: text.lines().count(),
            encoding: TextEncoding::Utf8,
            eol: LineEnding::Lf,
        }
    }

    fn file(path: &str, text: &str) -> OpenFile {
        OpenFile::from_content(content(path, text))
    }

    fn entry(path: &str, text: &str, original: &str) -> BackupEntry {
        BackupEntry {
            path: path.to_string(),
            text: text.to_string(),
            original: original.to_string(),
            etag: String::new(),
            mtime: 0,
            size: text.len() as u64,
            cursor: text.len(),
            encoding: TextEncoding::Utf8,
            eol: LineEnding::Lf,
        }
    }

    #[test]
    fn a_dirty_buffer_roundtrips_through_the_hot_exit_file() {
        let dir = std::env::temp_dir().join(format!("cobdeck-hot-exit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("backup.json");

        let mut dirty = file("notes/a.txt", "original\n");
        dirty.text.push_str("edited\n");
        dirty.touch();
        dirty.cursor = 3;
        let mut binary = file("image.bin", "x");
        binary.binary = true;
        binary.text.push('y');
        binary.touch();
        let mut read_only = file("locked.txt", "x");
        read_only.read_only = true;
        read_only.text.push('y');
        read_only.touch();

        write_backup_file(
            &path,
            &[dirty, file("clean.txt", "unchanged\n"), binary, read_only],
        );
        let text = std::fs::read_to_string(&path).unwrap();
        let backup: BackupFile = serde_json::from_str(&text).unwrap();
        assert_eq!(backup.entries.len(), 1, "only a lossable buffer is saved");
        let saved = &backup.entries[0];
        assert_eq!(saved.path, "notes/a.txt");
        assert_eq!(saved.text, "original\nedited\n");
        assert_eq!(saved.original, "original\n");
        assert_eq!(saved.cursor, 3);

        // Once nothing is dirty the stale backup must not survive the restart.
        write_backup_file(&path, &[file("notes/a.txt", "original\n")]);
        assert!(!path.exists(), "a clean workspace leaves no backup file");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_restored_dirty_tab_keeps_its_slot_and_its_text() {
        let mut tabs = vec![
            file("a.txt", "disk a\n"),
            file("b.txt", "disk b\n"),
            file("c.txt", "disk c\n"),
        ];
        restore_backup_entry(
            &mut tabs,
            entry("b.txt", "saved b\n", "disk b\n"),
            None,
            |_| None,
            |_| true,
        );
        let paths: Vec<&str> = tabs.iter().map(|tab| tab.path.as_str()).collect();
        assert_eq!(paths, ["a.txt", "b.txt", "c.txt"], "the tab order is kept");
        assert_eq!(tabs[1].text, "saved b\n");
        assert_eq!(tabs[1].original, "disk b\n");
        assert!(tabs[1].dirty());
        assert!(!tabs[1].orphan);
    }

    #[test]
    fn a_backup_over_a_changed_file_stays_dirty_against_the_saved_original() {
        let mut tabs = Vec::new();
        restore_backup_entry(
            &mut tabs,
            entry("a.txt", "edited\n", "original\n"),
            None,
            |_| Some(content("a.txt", "changed on disk\n")),
            |_| true,
        );
        assert_eq!(tabs.len(), 1);
        // The backup wins over the disk: the user sees the text they had
        // unsaved, and `original` still describes the file they started from.
        assert_eq!(tabs[0].text, "edited\n");
        assert_eq!(tabs[0].original, "original\n");
        assert!(tabs[0].dirty());
        assert!(!tabs[0].orphan, "the file still exists on disk");
    }

    #[test]
    fn a_backup_for_a_deleted_file_restores_an_orphan_that_keeps_the_text() {
        let mut tabs = Vec::new();
        restore_backup_entry(
            &mut tabs,
            entry("gone.txt", "alpha\nbeta\n", "alpha\n"),
            Some(Path::new("workspace")),
            |_| None,
            |_| false,
        );
        assert_eq!(tabs.len(), 1);
        assert!(tabs[0].orphan);
        assert_eq!(tabs[0].text, "alpha\nbeta\n");
        assert_eq!(tabs[0].original, "alpha\n");
        assert_eq!(tabs[0].abs_path, Path::new("workspace").join("gone.txt"));
        assert!(tabs[0].dirty(), "the dirty text is the only copy left");
    }

    #[test]
    fn a_saved_buffer_with_no_difference_restores_nothing() {
        let mut tabs = vec![file("a.txt", "same\n")];
        restore_backup_entry(
            &mut tabs,
            entry("a.txt", "same\n", "same\n"),
            None,
            |_| Some(content("a.txt", "same\n")),
            |_| true,
        );
        assert_eq!(tabs.len(), 1);
        assert_eq!(tabs[0].text, "same\n");
        assert!(!tabs[0].dirty());
    }

    #[test]
    fn a_restored_cursor_lands_on_a_character_boundary() {
        let mut tabs = Vec::new();
        let mut saved = entry("\u{3b1}.txt", "\u{3b1}\u{3b2} edited", "\u{3b1}\u{3b2}");
        // Byte 1 is inside the two-byte alpha; restoring it verbatim would
        // panic on the next slice.
        saved.cursor = 1;
        restore_backup_entry(&mut tabs, saved, None, |_| None, |_| true);
        assert_eq!(tabs[0].cursor, 0);
    }
}
