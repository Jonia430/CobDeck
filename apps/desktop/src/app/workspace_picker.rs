//! A host selection is provisional. Only a validated workspace (or a
//! workspace already open on that host) changes the window's active host.
use super::host::{HostConnection, HostSlot, HostState};
use super::overlays::Overlay;
use super::{DeckApp, menu_action};
use crate::i18n::{tr, tr_args};
use crate::last_session::{HostIdentity, HostRef};
use crate::prefs;
use crate::prefs::Prefs;
use crate::remote::{RemoteWindow, expand_remote_tilde};
use cob_connections::RecentEntry;
use cob_server_client::Client;
use cob_workspace::Workspace;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::label::Label;
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, Selectable as _, Sizable as _, StyledExt as _,
    h_flex, v_flex,
};
use gpui_kit::prelude::*;
use gpui_kit::*;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use super::recent::{
    load_recent_store, load_recent_workspaces_for_scope, recent_entry_input,
    recent_entry_matches_scope, recent_workspaces_path,
};

/// VS Code-style path suggestions for the add-workspace dialog. Unlike the
/// workspace-scoped backend, this lists any absolute directory on the host
/// through the window's control connection, so it can start at `~` and walk
/// outside the active workspace.
#[derive(Default)]
struct RemotePicker {
    /// The input text the current suggestions belong to.
    query: String,
    dirs: Vec<cob_server_protocol::HostDirEntry>,
    loading: bool,
    error: Option<SharedString>,
    /// Bumped per query; a late Server reply for an older query is dropped.
    generation: u64,
}

pub(super) struct WorkspacePicker {
    target: HostIdentity,
    hosts: Vec<HostIdentity>,
    recent: Vec<RecentRow>,
    pub(super) input: Entity<InputState>,
    _input_sub: Subscription,
    search: Entity<InputState>,
    _search_sub: Subscription,
    remote: Option<RemoteWindow>,
    dirs: RemotePicker,
    busy: bool,
    /// Resume only when authentication completes for this exact account.
    pending: Option<String>,
    pub(super) group: Option<(String, String)>,
}

#[derive(Clone)]
struct RecentRow {
    file: PathBuf,
    host: HostIdentity,
    entry: RecentEntry,
    project: String,
}

impl RecentRow {
    fn matches(&self, target: Option<&HostIdentity>, query: &str) -> bool {
        target.is_none_or(|host| {
            recent_entry_matches_scope(&self.entry, host.ssh().is_some(), Some(host))
        }) && (query.is_empty()
            || self.project.to_lowercase().contains(query)
            || self.host.label().to_lowercase().contains(query)
            || self.entry.display().to_lowercase().contains(query))
    }
}

fn collect_recent(local: &Path, remote_dir: &Path, mut files: Vec<PathBuf>) -> Vec<RecentRow> {
    files.push(local.to_owned());
    if let Ok(children) = std::fs::read_dir(remote_dir) {
        for child in children.flatten() {
            if child.file_type().is_ok_and(|kind| kind.is_dir()) {
                files.push(child.path().join("recents.json"));
            }
        }
    }
    files.sort();
    files.dedup();
    let mut rows = Vec::new();
    for file in files {
        if !file.is_file() {
            continue;
        }
        for entry in load_recent_store(&file).entries() {
            let host = match entry {
                RecentEntry::Local { .. } if file == local => HostIdentity::Local,
                RecentEntry::Ssh {
                    user, host, port, ..
                } => HostIdentity::new(user, host, *port),
                _ => continue,
            };
            if let Some(path) = recent_entry_input(entry) {
                let project = path
                    .rsplit(['/', '\\'])
                    .find(|part| !part.is_empty())
                    .unwrap_or(&path)
                    .to_string();
                rows.push(RecentRow {
                    file: file.clone(),
                    host,
                    entry: entry.clone(),
                    project,
                });
            }
        }
    }
    rows.sort_by_key(|row| std::cmp::Reverse(row.entry.opened_at_ms()));
    rows
}

impl DeckApp {
    fn picker_history(&self) -> Vec<RecentRow> {
        let mut local = recent_workspaces_path(&prefs::workspaces_path());
        let mut files = Vec::new();
        for id in &self.host_order {
            let Some(identity) = self.host_identity(id) else {
                continue;
            };
            let (workspaces, path) = if self.active_host.as_ref() == Some(&identity) {
                (&self.host.workspaces, self.recent_workspaces_path())
            } else if let Some(slot) = self.hosts.get(id) {
                (
                    &slot.state.workspaces,
                    recent_workspaces_path(&slot.state.workspaces_path),
                )
            } else {
                continue;
            };
            let path = if identity == HostIdentity::Local {
                if self.local_host.is_none() {
                    local = path;
                }
                local.clone()
            } else {
                path
            };
            if !path.exists() {
                load_recent_workspaces_for_scope(
                    &path,
                    workspaces.workspaces(),
                    identity.ssh().is_some(),
                    Some(&identity),
                );
            }
            files.push(path);
        }
        let mut rows = collect_recent(&local, &prefs::state_dir().join("remote"), files);
        for row in &mut rows {
            let Some(set) = self.workspaces_on_host(Some(&row.host.id())) else {
                continue;
            };
            let existing = match &row.entry {
                RecentEntry::Local { root, .. } => set.find_projected_local(root),
                RecentEntry::Ssh { path, .. } => set.find_remote(path),
            };
            if let Some(project) = existing {
                row.project.clone_from(&project.name);
            }
        }
        rows
    }

    pub(super) fn refresh_picker_hosts(&mut self) {
        if let Some(mut picker) = self.workspace_picker.take() {
            picker.hosts = self.picker_hosts(&picker.recent);
            self.workspace_picker = Some(picker);
        }
    }

    pub(super) fn return_to_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.dismiss_ssh(cx);
        let Some(picker) = self.workspace_picker.as_mut() else {
            return;
        };
        picker.busy = false;
        picker.pending = None;
        let input = picker.input.clone();
        self.show_overlay(Overlay::AddWorkspace, window, cx);
        window.defer(cx, move |window, cx| {
            input.update(cx, |state, cx| state.focus(window, cx))
        });
        cx.notify();
    }

    fn picker_hosts(&self, recent: &[RecentRow]) -> Vec<HostIdentity> {
        let mut hosts = vec![HostIdentity::Local];
        hosts.extend(
            self.host_order
                .iter()
                .filter_map(|id| self.host_identity(id)),
        );
        hosts.extend(
            crate::connections::saved_sessions()
                .into_iter()
                .map(|s| HostIdentity::new(s.user, s.host, s.port)),
        );
        hosts.extend(recent.iter().map(|row| row.host.clone()));
        let mut seen = HashSet::new();
        hosts.retain(|host| seen.insert(host.id()));
        hosts
    }

    fn forget_recent_workspace(&mut self, row: &RecentRow, cx: &mut Context<Self>) {
        let mut store = load_recent_store(&row.file);
        if store.forget(&row.entry)
            && let Err(error) = store.save(&row.file)
        {
            log::warn!("saving recent workspaces: {error}");
            return;
        }
        let recent = self.picker_history();
        let hosts = self.picker_hosts(&recent);
        if let Some(picker) = &mut self.workspace_picker {
            picker.recent = recent;
            picker.hosts = hosts;
        }
        cx.notify();
    }

    pub(super) fn open_add_workspace(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let host = self.active_host.clone().unwrap_or(HostIdentity::Local);
        self.open_add_workspace_on(host, window, cx);
    }

    pub(super) fn open_add_workspace_on(
        &mut self,
        host: HostIdentity,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.drop_palette();
        self.settings.open = false;
        self.dismiss_ssh(cx);
        let recent = self.picker_history();
        let hosts = self.picker_hosts(&recent);
        let search =
            cx.new(|cx| InputState::new(window, cx).placeholder(tr("搜索项目、路径或主机…")));
        let search_sub = cx.subscribe(&search, |_, _, _: &InputEvent, cx| cx.notify());
        let (input, sub) = self.workspace_input(&host, window, cx);
        let remote = self.remote_for_picker(&host);
        if host.ssh().is_some() {
            input.update(cx, |state, cx| state.set_value("~/", window, cx));
        }
        let needs_login = remote.is_none() && host.ssh().is_some();
        self.workspace_picker = Some(WorkspacePicker {
            target: host.clone(),
            hosts,
            recent,
            input,
            _input_sub: sub,
            search,
            _search_sub: search_sub,
            remote,
            dirs: RemotePicker::default(),
            busy: false,
            pending: None,
            group: None,
        });
        self.show_overlay(Overlay::AddWorkspace, window, cx);
        if needs_login && let HostIdentity::Ssh(account) = host {
            self.authenticate_picker(account, window, cx);
        } else {
            self.picker_ready(window, cx);
        }
    }

    fn workspace_input(
        &self,
        host: &HostIdentity,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (Entity<InputState>, Subscription) {
        let placeholder = if host.ssh().is_some() {
            tr("远程目录的绝对路径（例如 /srv/app）…")
        } else {
            tr("工作区目录的绝对路径…")
        };
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
        let sub =
            cx.subscribe_in(
                &input,
                window,
                |this, _, event: &InputEvent, window, cx| match event {
                    InputEvent::PressEnter { .. } => this.add_workspace_from_input(window, cx),
                    InputEvent::Change => this.sync_remote_picker(window, cx),
                    _ => {}
                },
            );
        (input, sub)
    }

    fn remote_for_picker(&self, host: &HostIdentity) -> Option<RemoteWindow> {
        let remote = if self.active_host_id().as_deref() == Some(&host.id()) {
            self.host.remote.as_ref()
        } else {
            self.hosts
                .get(&host.id())
                .and_then(|slot| slot.state.remote.as_ref())
        };
        remote
            .filter(|remote| remote.control.is_connected_now())
            .cloned()
    }

    /// Replacing the input also invalidates callbacks from the previous host,
    /// even if the user switches A -> B -> A or reopens the same dialog.
    fn select_workspace_host(
        &mut self,
        host: HostIdentity,
        path: Option<String>,
        login: Option<RemoteWindow>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let remote = self.remote_for_picker(&host).or(login).or_else(|| {
            let picker = self.workspace_picker.as_ref()?;
            picker
                .remote
                .clone()
                .filter(|r| picker.target.id() == host.id() && r.control.is_connected_now())
        });
        let (input, sub) = self.workspace_input(&host, window, cx);
        let Some(picker) = &mut self.workspace_picker else {
            return;
        };
        picker.target = host.clone();
        picker.remote = remote;
        picker.input = input.clone();
        picker._input_sub = sub;
        picker.dirs = RemotePicker::default();
        picker.pending = path.clone();
        picker.busy = false;
        if !picker.hosts.iter().any(|h| h.id() == host.id()) {
            picker.hosts.push(host.clone());
        }
        let value = path.unwrap_or_else(|| {
            if host.ssh().is_some() {
                "~/".into()
            } else {
                String::new()
            }
        });
        input.update(cx, |state, cx| state.set_value(value, window, cx));
        cx.notify();
        if let HostIdentity::Ssh(account) = host
            && picker.remote.is_none()
        {
            self.authenticate_picker(account, window, cx);
            return;
        }
        self.picker_ready(window, cx);
    }

    fn picker_ready(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(picker) = &mut self.workspace_picker else {
            return;
        };
        picker.busy = false;
        if picker.pending.take().is_some() {
            self.add_workspace_from_input(window, cx);
        } else {
            let input = picker.input.clone();
            window.defer(cx, move |window, cx| {
                input.update(cx, |state, cx| state.focus(window, cx))
            });
            self.sync_remote_picker(window, cx);
        }
        cx.notify();
    }

    fn authenticate_picker(
        &mut self,
        account: HostRef,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(picker) = &mut self.workspace_picker else {
            return;
        };
        let mut config =
            match crate::connections::saved_login(&account.user, &account.host, account.port) {
                Ok(Some(saved)) => Self::config_for_saved_login(&account.host, account.port, saved),
                result => {
                    let error = result.err().map(|e| {
                        tr_args("无法读取已保存的凭据：{error}", &[("error", e.to_string())])
                    });
                    self.fill_ssh_account(
                        &account.user,
                        &account.host,
                        account.port,
                        error,
                        window,
                        cx,
                    );
                    return;
                }
            };
        config.resolve_alias();
        picker.busy = true;
        let input = picker.input.clone();
        let (tx, rx) = async_channel::bounded(1);
        #[cfg(test)]
        let fixture_home = self.transport_fixture_home.clone();
        crate::runtime::runtime().spawn(async move {
            let _ = tx
                .send(
                    crate::remote::connect(
                        config,
                        #[cfg(test)]
                        fixture_home,
                    )
                    .await,
                )
                .await;
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(result) = rx.recv().await else { return };
            let _ = this.update_in(cx, |this, window, cx| {
                if this.shell_overlay != Some(Overlay::AddWorkspace) {
                    return;
                }
                let Some(picker) = this.workspace_picker.as_mut().filter(|p| p.input == input)
                else {
                    return;
                };
                picker.busy = false;
                match result {
                    Ok(start) => this.picker_authenticated(start.into(), window, cx),
                    Err(error) => this.fill_ssh_account(
                        &account.user,
                        &account.host,
                        account.port,
                        Some(error),
                        window,
                        cx,
                    ),
                }
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn picker_authenticated(
        &mut self,
        remote: RemoteWindow,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let host = HostIdentity::from_remote(&remote);
        let path = self
            .workspace_picker
            .as_mut()
            .filter(|p| p.target.id() == host.id())
            .and_then(|p| p.pending.take());
        if self.ssh_form.is_some() {
            self.dismiss_ssh(cx);
            self.show_overlay(Overlay::AddWorkspace, window, cx);
        }
        self.select_workspace_host(host, path, Some(remote), window, cx);
    }

    pub(super) fn add_workspace_from_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(picker) = self.workspace_picker.as_mut().filter(|p| !p.busy) else {
            return;
        };
        let raw = picker.input.read(cx).value().trim().to_string();
        if raw.is_empty() {
            return;
        }
        if let Some(account) = picker.target.ssh().cloned()
            && picker
                .remote
                .as_ref()
                .is_none_or(|r| !r.control.is_connected_now())
        {
            picker.pending = Some(raw);
            self.authenticate_picker(account, window, cx);
            return;
        }
        // An open project already has a canonical root and a live space.
        // Navigating to it must work even when directory RPCs are unavailable.
        let host = picker.target.id();
        if let Some(workspace) = self.live_workspace(&host, &raw) {
            self.collapsed_hosts.remove(&host);
            self.install_host(&host, window, cx);
            self.finish_add_workspace(workspace, window, cx);
            return;
        }
        self.open_workspace_path(raw, window, cx);
    }

    fn live_workspace(&self, host: &str, path: &str) -> Option<Workspace> {
        let (set, spaces) = if self.active_host_id().as_deref() == Some(host) {
            (&self.host.workspaces, &self.host.spaces)
        } else {
            let state = &self.hosts.get(host)?.state;
            (&state.workspaces, &state.spaces)
        };
        let workspace = if host == "local" {
            set.find_projected_local(Path::new(path))?
        } else {
            if !self.host_is_connected(host) {
                return None;
            }
            set.find_remote(path)?
        };
        spaces
            .contains_key(&workspace.id)
            .then(|| workspace.clone())
    }

    /// Both the path field and history use the selected server's canonical
    /// directory RPC. Never resolve an SSH path against the local filesystem.
    pub(super) fn open_workspace_path(
        &mut self,
        raw: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (target, mut remote, input) = if let Some(picker) = &mut self.workspace_picker {
            picker.busy = true;
            (
                picker.target.clone(),
                picker.remote.clone(),
                Some(picker.input.clone()),
            )
        } else {
            let Some(host) = self.active_host.clone() else {
                return;
            };
            (host, self.host.remote.clone(), None)
        };
        let generation = self.host_generation;
        let local_client = self.local_client.clone().filter(|c| !c.is_closed());
        let local_host = (target == HostIdentity::Local && local_client.is_none()).then(|| {
            self.local_host
                .get_or_insert_with(|| crate::local_server::LocalHost::for_app(cx))
                .clone()
        });
        let (tx, rx) = async_channel::bounded(1);
        crate::runtime::runtime().spawn(async move {
            let result: anyhow::Result<_> = async {
                let (client, path) = match &target {
                    HostIdentity::Local => {
                        let client = match local_client {
                            Some(client) => client,
                            None => local_host.unwrap().connect().await?,
                        };
                        (
                            client,
                            std::env::current_dir()?.join(&raw).display().to_string(),
                        )
                    }
                    HostIdentity::Ssh(_) => {
                        let Some(login) = &mut remote else {
                            anyhow::bail!("{}", tr("没有活动的 SSH 连接"))
                        };
                        let client = picker_client(login).await?;
                        login.client = Some(client.clone());
                        (client, expand_remote_tilde(&raw, &login.home))
                    }
                };
                let root = client.host_canonical_dir(&path).await?.path;
                Ok((root, client, remote))
            }
            .await;
            let _ = tx.send((result, raw)).await;
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok((result, raw)) = rx.recv().await else {
                return;
            };
            let _ = this.update_in(cx, |this, window, cx| {
                if let Some(input) = input {
                    let Some(picker) = this.workspace_picker.as_mut().filter(|p| p.input == input)
                    else {
                        return;
                    };
                    picker.busy = false;
                    cx.notify();
                    if input.read(cx).value().trim() != raw
                        || this.shell_overlay != Some(Overlay::AddWorkspace)
                    {
                        return;
                    }
                }
                if generation != this.host_generation {
                    return;
                }
                let (root, client, remote) = match result {
                    Ok(data) => data,
                    Err(error) => {
                        this.workspace_add_failed(format!("{error:#}"), window, cx);
                        return;
                    }
                };
                let workspace = if let Some(remote) = remote {
                    this.install_remote(remote, window, cx);
                    this.host.workspaces.add_remote(root).map_err(|e| e.to_string())
                } else {
                    this.install_local(client, window, cx);
                    Ok(this.host.workspaces.project_local(root.into()))
                };
                match workspace {
                    Ok(workspace) => this.finish_add_workspace(workspace, window, cx),
                    Err(error) => this.workspace_add_failed(error, window, cx),
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn install_local(&mut self, client: Arc<Client>, window: &mut Window, cx: &mut Context<Self>) {
        self.local_client = Some(client);
        self.collapsed_hosts.remove("local");
        if self.active_host == Some(HostIdentity::Local) {
            return;
        }
        if !self.hosts.contains_key("local") {
            self.host_order.insert(0, "local".into());
            self.hosts.insert(
                "local".into(),
                HostSlot {
                    identity: HostIdentity::Local,
                    connection: HostConnection::Connected,
                    error: None,
                    ever_connected: true,
                    state: HostState::load_local(),
                },
            );
        }
        self.install_host("local", window, cx);
    }

    fn sync_remote_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(picker) = &mut self.workspace_picker else {
            return;
        };
        let Some(remote) = picker.remote.clone().filter(|_| !picker.busy) else {
            return;
        };
        let input = picker.input.clone();
        let mut query = input.read(cx).value().to_string();
        if query == "~" {
            query.push('/');
        }
        if query == picker.dirs.query {
            return;
        }
        let generation = picker.dirs.generation.wrapping_add(1);
        picker.dirs = RemotePicker {
            query: query.clone(),
            generation,
            ..Default::default()
        };
        cx.notify();
        let Some((parent, prefix)) = crate::remote::split_remote_query(&query, &remote.home) else {
            return;
        };
        picker.dirs.loading = true;
        cx.spawn_in(window, async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(160))
                .await;
            let current = |p: &WorkspacePicker| p.input == input && p.dirs.generation == generation;
            if this
                .update(cx, |app, _| {
                    app.workspace_picker.as_ref().is_some_and(current)
                })
                .ok()
                != Some(true)
            {
                return;
            }
            let (tx, rx) = async_channel::bounded(1);
            crate::runtime::runtime().spawn(async move {
                let result: anyhow::Result<_> = async {
                    Ok(picker_client(&remote)
                        .await?
                        .host_list_dirs(&parent)
                        .await?
                        .dirs)
                }
                .await;
                let _ = tx.send(result).await;
            });
            let Ok(result) = rx.recv().await else { return };
            let _ = this.update_in(cx, |app, _, cx| {
                let Some(picker) = app.workspace_picker.as_mut().filter(|p| current(p)) else {
                    return;
                };
                picker.dirs.loading = false;
                match result {
                    Ok(dirs) => {
                        let needle = prefix.to_lowercase();
                        picker.dirs.dirs = dirs
                            .into_iter()
                            .filter(|dir| dir.name.to_lowercase().starts_with(&needle))
                            .take(12)
                            .collect();
                    }
                    Err(error) => {
                        picker.dirs.error = Some(
                            tr_args("无法列出目录：{error}", &[("error", format!("{error:#}"))])
                                .into(),
                        )
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn pick_local_workspace_folder(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(picker) = self
            .workspace_picker
            .as_ref()
            .filter(|p| p.target == HostIdentity::Local)
        else {
            return;
        };
        let input = picker.input.clone();
        let receiver = cx.prompt_for_paths(gpui_kit::PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: None,
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = receiver.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let _ = this.update_in(cx, |this, window, cx| {
                if this
                    .workspace_picker
                    .as_ref()
                    .is_none_or(|p| p.input != input)
                {
                    return;
                }
                input.update(cx, |state, cx| {
                    state.set_value(path.to_string_lossy().into_owned(), window, cx);
                    state.focus(window, cx);
                });
                cx.notify();
            });
        })
        .detach();
    }

    fn pick_remote_dir(&mut self, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(picker) = &self.workspace_picker else {
            return;
        };
        picker.input.update(cx, |state, cx| {
            state.set_value(format!("{}/", path.trim_end_matches('/')), window, cx);
            state.focus(window, cx);
        });
        self.sync_remote_picker(window, cx);
    }

    fn workspace_host_button(
        &self,
        picker: &WorkspacePicker,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let hosts = picker.hosts.clone();
        let selected = picker.target.id();
        let weak = cx.weak_entity();
        Button::new("v1-add-ws-host")
            .w_full()
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .gap_2()
                    .child(
                        Icon::new(if picker.target == HostIdentity::Local {
                            IconName::SquareTerminal
                        } else {
                            IconName::Server
                        })
                        .small(),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(picker.target.label()),
                    )
                    .child(Icon::new(IconName::ChevronDown).xsmall()),
            )
            .dropdown_menu(move |mut menu, window, cx| {
                menu = menu.max_h(px(330.)).scrollable(true);
                for host in &hosts {
                    let weak = weak.clone();
                    let target = host.clone();
                    menu = menu.item(
                        menu_action(host.label(), true, move |window, cx| {
                            let weak = weak.clone();
                            let target = target.clone();
                            window.defer(cx, move |window, cx| {
                                let _ = weak.update(cx, |app, cx| {
                                    app.select_workspace_host(target, None, None, window, cx)
                                });
                            });
                        })
                        .checked(selected == host.id()),
                    );
                }
                let weak = weak.clone();
                let manage = weak.clone();
                menu.item(PopupMenuItem::separator())
                    .item(menu_action(
                        tr("添加 SSH 服务器…"),
                        true,
                        move |window, cx| {
                            let weak = weak.clone();
                            window.defer(cx, move |window, cx| {
                                let _ = weak.update(cx, |app, cx| {
                                    if let Some(picker) = &mut app.workspace_picker {
                                        picker.pending = None;
                                        app.open_ssh_form(window, cx);
                                    }
                                });
                            });
                        },
                    ))
                    .submenu(
                        tr("管理 SSH 服务器…"),
                        window,
                        cx,
                        move |menu, _, _| {
                            Self::ssh_history_menu(
                                menu,
                                &crate::connections::saved_sessions(),
                                &manage,
                            )
                        },
                    )
            })
            .into_any_element()
    }

    fn recent_workspace_list(
        &self,
        picker: &WorkspacePicker,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let scoped = cx.global::<Prefs>().recent_current_host_only;
        let query = picker.search.read(cx).value().trim().to_lowercase();
        let rows =
            picker
                .recent
                .iter()
                .filter(|row| row.matches(scoped.then_some(&picker.target), &query))
                .enumerate()
                .map(|(index, row)| {
                    let host = row.host.clone();
                    let path = recent_entry_input(&row.entry).unwrap_or_default();
                    let remove = row.clone();
                    let label = host.label();
                    let detail = format!("{} · {}", label, path);
                    let project = row.project.clone();
                    let connected = host.ssh().is_some() && self.host_is_connected(&host.id());
                    let icon = if host == HostIdentity::Local {
                        IconName::FolderClock
                    } else {
                        IconName::Server
                    };
                    h_flex()
                        .w_full()
                        .items_center()
                        .gap_1()
                        .child(
                            Button::new(("v1-add-ws-recent-open", index))
                                .ghost()
                                .small()
                                .flex_1()
                                .min_w_0()
                                .tooltip(detail.clone())
                                .accessibility_label(detail)
                                .h(px(43.))
                                .child(
                                    h_flex()
                                        .w_full()
                                        .items_center()
                                        .gap_2()
                                        .child(Icon::new(icon).xsmall())
                                        .child(
                                            v_flex()
                                                .flex_1()
                                                .min_w_0()
                                                .child(div().truncate().child(
                                                    Label::new(project).text_sm().font_medium(),
                                                ))
                                                .child(
                                                    div().truncate().child(
                                                        Label::new(path.clone())
                                                            .text_xs()
                                                            .text_color(muted),
                                                    ),
                                                ),
                                        )
                                        .when(connected, |row| {
                                            row.child(
                                                div()
                                                    .size(px(6.))
                                                    .rounded_full()
                                                    .bg(cx.theme().success),
                                            )
                                        })
                                        .child(
                                            div().max_w(px(185.)).truncate().child(
                                                Label::new(label).text_xs().text_color(muted),
                                            ),
                                        ),
                                )
                                .on_click(cx.listener(move |app, _, window, cx| {
                                    app.select_workspace_host(
                                        host.clone(),
                                        Some(path.clone()),
                                        None,
                                        window,
                                        cx,
                                    );
                                })),
                        )
                        .child(
                            Button::new(("v1-add-ws-recent-remove", index))
                                .ghost()
                                .xsmall()
                                .icon(IconName::Trash)
                                .text_color(muted)
                                .tooltip(tr("从历史中移除"))
                                .accessibility_label(tr("从历史中移除"))
                                .on_click(cx.listener(move |app, _, _, cx| {
                                    app.forget_recent_workspace(&remove, cx)
                                })),
                        )
                        .into_any_element()
                })
                .collect::<Vec<_>>();
        let scope = |id: &'static str, label: String, current: bool| {
            Button::new(id)
                .ghost()
                .xsmall()
                .label(label)
                .selected(scoped == current)
                .on_click(cx.listener(move |_, _, _, cx| {
                    prefs::update(cx, |prefs| prefs.recent_current_host_only = current);
                    cx.notify();
                }))
        };
        v_flex()
            .w_full()
            .gap_1()
            .child(
                h_flex()
                    .w_full()
                    .gap_1()
                    .items_center()
                    .child(Label::new(tr("最近打开")).text_xs().text_color(muted))
                    .child(div().flex_1())
                    .child(scope("v1-recent-all", tr("全部主机"), false))
                    .child(scope("v1-recent-scoped", tr("当前主机"), true)),
            )
            .child(Input::new(&picker.search).small())
            .when(rows.is_empty(), |view| {
                view.child(
                    Label::new(if query.is_empty() {
                        tr("还没有最近打开的工作区")
                    } else {
                        tr("没有匹配的工作区")
                    })
                    .text_xs()
                    .text_color(muted),
                )
            })
            .child(
                v_flex()
                    .items_start()
                    .w_full()
                    .max_h(px(155.))
                    .overflow_y_scrollbar()
                    .children(rows),
            )
            .into_any_element()
    }

    pub(super) fn add_workspace_card(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(form) = &self.workspace_picker else {
            return div().into_any_element();
        };
        let input = form.input.clone();
        let is_remote = form.target.ssh().is_some();
        let path_input = if is_remote {
            Input::new(&input).into_any_element()
        } else {
            h_flex()
                .w_full()
                .items_center()
                .gap_2()
                .child(div().flex_1().min_w_0().child(Input::new(&input)))
                .child(
                    Button::new("v1-add-ws-browse")
                        .ghost()
                        .icon(IconName::FolderOpen)
                        .tooltip(tr("选择文件夹…"))
                        .accessibility_label(tr("选择文件夹…"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.pick_local_workspace_folder(window, cx);
                        })),
                )
                .into_any_element()
        };
        let picker = is_remote.then(|| {
            (
                form.dirs.dirs.clone(),
                form.dirs.loading,
                form.dirs.error.clone(),
            )
        });
        let picker_view = picker.map(|(dirs, loading, error)| {
            let rows: Vec<AnyElement> = dirs
                .into_iter()
                .map(|entry| {
                    let path = entry.path.clone();
                    Button::new(SharedString::from(format!("v1-remote-dir-{}", entry.path)))
                        .ghost()
                        .small()
                        .w_full()
                        .child(
                            h_flex()
                                .w_full()
                                .items_center()
                                .gap_2()
                                .child(Icon::new(IconName::Folder).xsmall())
                                .child(Label::new(entry.name).text_sm()),
                        )
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.pick_remote_dir(&path, window, cx);
                        }))
                        .into_any_element()
                })
                .collect();
            v_flex()
                .items_start()
                .w_full()
                .max_h(px(116.0))
                .overflow_y_scrollbar()
                .children(rows)
                .children((loading || error.is_some()).then(|| {
                    Label::new(if loading {
                        tr("正在读取目录…").to_string()
                    } else {
                        error.unwrap_or_default().to_string()
                    })
                    .text_xs()
                    .text_color(cx.theme().danger)
                }))
        });
        v_flex()
            .id("v1-add-workspace-card")
            .occlude()
            .w_full()
            .gap_3()
            .pt_2()
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .gap_2()
                    .child(Label::new(tr("主机")).text_sm())
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(self.workspace_host_button(form, cx)),
                    ),
            )
            .child(path_input)
            .children(picker_view)
            .child(self.recent_workspace_list(form, cx))
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("v1-add-ws-cancel")
                            .small()
                            .label(tr("取消"))
                            .on_click(
                                cx.listener(|this, _, window, cx| this.close_overlays(window, cx)),
                            ),
                    )
                    .child(
                        Button::new("v1-add-ws-confirm")
                            .primary()
                            .small()
                            .disabled(form.busy)
                            .label(if form.busy {
                                tr("正在连接…")
                            } else {
                                tr("打开工作区")
                            })
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.add_workspace_from_input(window, cx);
                            })),
                    ),
            )
            .into_any_element()
    }
}

async fn picker_client(remote: &RemoteWindow) -> anyhow::Result<Arc<Client>> {
    if let Some(client) = remote.client.as_ref().filter(|c| !c.is_closed()) {
        return Ok(client.clone());
    }
    remote.deploy_server().await
}

#[cfg(test)]
mod tests;
