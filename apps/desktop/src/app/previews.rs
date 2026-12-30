//! Open files, diffs and comparisons, subscribe to panes and save editors.

use super::{DeckApp, PaneItem, PaneKind, PaneKindTag, Space};
use crate::backend::Backend;
use crate::diff_pane::DiffPane;
use crate::editor::{EditorEvent, EditorPane, SaveOutcome};
use crate::i18n::{tr, tr_args};
use crate::search_model::SearchLocation;
use crate::server_backend::ServerFs;
use cob_fs::FsError;
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::notification::Notification;
use gpui_kit::prelude::*;
use gpui_kit::*;

/// Point a remote image's `abs_path` at a content-addressed local temp file so
/// `img()` can load it. A failed read or cache write leaves the binary hint
/// rather than a blank preview. Used by both a fresh open and tab restore: the
/// cache file can be pruned between runs, so restore must re-create it.
pub(super) async fn cache_remote_image(
    backend: &Backend,
    path: &str,
    content: &mut cob_fs::FileContent,
) {
    if !content.image {
        return;
    }
    match backend.read_bytes(path).resolve().await {
        Ok(image) => {
            match crate::image_cache::write_remote(&content.path, &image.etag, &image.bytes) {
                Ok(cached) => content.abs_path = cached,
                Err(error) => {
                    log::warn!("1.0 remote image {} cache failed: {error}", content.path);
                    content.image = false;
                    content.binary = true;
                }
            }
        }
        Err(error) => {
            log::warn!("1.0 remote image {} read failed: {error}", content.path);
            content.image = false;
            content.binary = true;
        }
    }
}

impl DeckApp {
    pub(super) fn install_editor(
        space: &mut Space,
        pane_id: String,
        editor: Entity<EditorPane>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let sub = Self::editor_subscription(&editor, window, cx);
        space.panes.insert(
            pane_id,
            PaneItem {
                kind: PaneKind::Editor(editor),
                _sub: Some(sub),
            },
        );
    }

    pub(super) fn editor_subscription(
        editor: &Entity<EditorPane>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Subscription {
        cx.subscribe_in(
            editor,
            window,
            |this, editor, event: &EditorEvent, window, cx| {
                match event {
                    EditorEvent::Saved => {
                        this.refresh_git(cx);
                        // The close dialog asked for this save; the tab closes
                        // only now that the write actually landed.
                        if this.close_guard.finish_save(editor) {
                            if editor.read(cx).is_dirty() {
                                cx.notify();
                                return;
                            }
                            let editor = editor.clone();
                            cx.defer_in(window, move |this, window, cx| {
                                if !editor.read(cx).is_dirty() {
                                    this.close_editor_tab(&editor, window, cx);
                                }
                            });
                        }
                    }
                    EditorEvent::SaveFailed => {
                        this.close_guard.finish_save(editor);
                    }
                    EditorEvent::Changed | EditorEvent::Reloaded => {}
                }
                cx.notify();
            },
        )
    }

    pub(super) fn install_diff(
        space: &mut Space,
        pane_id: String,
        diff: Entity<DiffPane>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(editor) = diff.read(cx).editor().cloned() {
            let sub = Self::editor_subscription(&editor, window, cx);
            diff.update(cx, |pane, _| pane.set_editor_subscription(sub));
        }
        let sub = cx.subscribe_in(&diff, window, Self::on_diff_event);
        space.panes.insert(
            pane_id,
            PaneItem {
                kind: PaneKind::Diff(diff),
                _sub: Some(sub),
            },
        );
    }

    /// Pin the active preview tab, then save it when it is an editor. Returns
    /// whether the file was written.
    pub(super) fn save_active_editor(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some((tab_id, editor)) = self.current_space().and_then(|space| {
            let tab = space.active_tab()?;
            Some((tab.id.clone(), space.active_pane()?.editor(cx).cloned()))
        }) else {
            return false;
        };
        let was_preview = self
            .current_space()
            .is_some_and(|space| space.is_preview_tab(&tab_id));
        if let Some(space) = self.current_space_mut() {
            space.clear_preview_tab(&tab_id);
        }
        // Preview tabs are not written to layouts.json until pinned; persist
        // now so the newly pinned file or diff tab survives a restart.
        if was_preview {
            self.persist_layouts(cx);
        }
        let Some(editor) = editor else {
            return false;
        };
        editor.update(cx, |pane, cx| pane.save(window, cx, false)) == SaveOutcome::Saved
    }

    /// `stat` every editor tab in the active workspace after the window
    /// becomes active again.
    pub(super) fn check_open_editors(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let editors: Vec<Entity<EditorPane>> = self
            .current_space()
            .map(|space| {
                space
                    .panes
                    .values()
                    .filter_map(|pane| pane.editor(cx))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        for editor in editors {
            editor.update(cx, |pane, cx| pane.check_external(window, cx));
        }
    }

    pub(super) fn autosave_all_editors(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let editors: Vec<Entity<EditorPane>> = self
            .host
            .spaces
            .values()
            .flat_map(|space| space.panes.values())
            .filter_map(|pane| pane.editor(cx))
            .cloned()
            .collect();
        for editor in editors {
            editor.update(cx, |pane, cx| {
                pane.autosave_if_needed(window, cx);
            });
        }
    }

    pub(crate) fn open_file(
        &mut self,
        ws_id: &str,
        path: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_file_at(ws_id, path, None, window, cx);
    }

    /// Search hits carry an exact selection. Ordinary opens preserve the cursor.
    pub(crate) fn open_file_at(
        &mut self,
        ws_id: &str,
        path: &str,
        location: Option<SearchLocation>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(space) = self.host.spaces.get_mut(ws_id) else {
            return;
        };
        space.preview_open_generation = space.preview_open_generation.wrapping_add(1);
        let preview_generation = space.preview_open_generation;
        let existing = self.host.spaces.get(ws_id).and_then(|space| {
            space.panes.iter().find_map(|(pane_id, pane)| {
                if pane.diff().is_some() && !pane.is_dirty(cx) {
                    return None;
                }
                pane.editor(cx)
                    .filter(|editor| editor.read(cx).path().as_ref() == path)
                    .map(|editor| (pane_id.clone(), editor.clone()))
            })
        });
        if let Some((pane_id, editor)) = existing {
            let tab_id = self
                .host
                .spaces
                .get(ws_id)
                .and_then(|space| space.layout.pane_tab(&pane_id))
                .map(|tab| tab.id.clone());
            if let Some(tab_id) = tab_id {
                if self.host.active_ws == ws_id {
                    self.activate_pane(&tab_id, &pane_id, window, cx);
                } else if let Some(space) = self.host.spaces.get_mut(ws_id) {
                    space.layout.activate_tab(&tab_id);
                    space.layout.set_active_pane(&tab_id, &pane_id);
                    self.persist_layouts(cx);
                }
            }
            editor.update(cx, |pane, cx| {
                pane.check_external(window, cx);
                if let Some(location) = &location {
                    pane.go_to_match(location, cx);
                    pane.focus(window, cx);
                }
            });
            return;
        }

        let Some(backend) = self
            .host
            .spaces
            .get(ws_id)
            .and_then(Space::backend)
            .cloned()
        else {
            window.push_notification(
                Notification::info(tr("工作区正在连接远程文件系统，请稍候…")),
                cx,
            );
            return;
        };
        let path = path.to_string();
        let ws_id = ws_id.to_string();
        let host_generation = self.host_generation;
        cx.spawn_in(window, async move |this, cx| {
            let mut result = backend.read_file(&path).resolve().await;
            if let Ok(content) = &mut result {
                cache_remote_image(&backend, &path, content).await;
            }
            let _ = this.update_in(cx, |this, window, cx| {
                if this.host_generation != host_generation {
                    return;
                }
                if this
                    .host
                    .spaces
                    .get(&ws_id)
                    .is_none_or(|space| space.preview_open_generation != preview_generation)
                {
                    return;
                }
                match result {
                    Ok(content) => {
                        let editor = cx.new(|cx| {
                            let mut editor = EditorPane::new(window, cx, &content, backend);
                            if let Some(location) = &location {
                                editor.go_to_match(location, cx);
                            }
                            editor
                        });
                        editor.update(cx, |editor, cx| {
                            editor.prefetch_remote_markdown_images(cx);
                        });
                        let title = editor.read(cx).title().to_string();
                        let pane_id = this.fresh_id('p');
                        let Some(space) = this.host.spaces.get_mut(&ws_id) else {
                            return;
                        };
                        Self::install_editor(space, pane_id.clone(), editor, window, cx);
                        if !this.place_file_tab(
                            &ws_id,
                            title,
                            pane_id.clone(),
                            PaneKindTag::Editor,
                            cx,
                        ) {
                            if let Some(space) = this.host.spaces.get_mut(&ws_id) {
                                space.panes.remove(&pane_id);
                            }
                            return;
                        }
                        if this.host.active_ws == ws_id {
                            this.focus_active_tab(window, cx);
                        }
                        this.persist_layouts(cx);
                        cx.notify();
                    }
                    Err(error) => {
                        window.push_notification(
                            Notification::error(tr_args(
                                "无法打开 {path}：{error}",
                                &[("path", path.to_string()), ("error", error.to_string())],
                            )),
                            cx,
                        );
                    }
                }
            });
        })
        .detach();
    }

    /// Open an absolute file that is outside the active workspace by
    /// rooting a standalone Server backend at its parent directory.
    pub(super) fn open_external_server_file(
        &mut self,
        ws_id: &str,
        absolute: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let path_label = absolute.to_string();
        let existing = self.host.spaces.get(ws_id).and_then(|space| {
            space.panes.iter().find_map(|(pane_id, pane)| {
                let editor = pane.editor(cx)?;
                let is_match = {
                    let editor = editor.read(cx);
                    editor.is_external() && editor.path().as_ref() == path_label
                };
                is_match.then(|| (pane_id.clone(), editor.clone()))
            })
        });
        if let Some((pane_id, editor)) = existing {
            if let Some(tab_id) = self
                .host
                .spaces
                .get(ws_id)
                .and_then(|space| space.layout.pane_tab(&pane_id))
                .map(|tab| tab.id.clone())
            {
                if self.host.active_ws == ws_id {
                    self.activate_pane(&tab_id, &pane_id, window, cx);
                } else if let Some(space) = self.host.spaces.get_mut(ws_id) {
                    space.layout.activate_tab(&tab_id);
                    space.layout.set_active_pane(&tab_id, &pane_id);
                    self.persist_layouts(cx);
                }
            }
            editor.update(cx, |editor, cx| editor.check_external(window, cx));
            return;
        }

        let backend = self.host.spaces.get(ws_id).and_then(Space::backend);
        let control = backend.map(ServerFs::client);
        let Some(control) = control else {
            window.push_notification(Notification::info(tr("请先连接工作区")), cx);
            return;
        };

        let path = absolute.to_string();
        let ws_id = ws_id.to_string();
        let host_generation = self.host_generation;
        cx.spawn_in(window, async move |this, cx| {
            let (tx, rx) = async_channel::bounded(1);
            let task_path = path.clone();
            crate::runtime::runtime().spawn(async move {
                let opened = crate::backend::Backend::external_file(control, &task_path).await;
                let _ = tx.send(opened).await;
            });
            let opened = rx
                .recv()
                .await
                .unwrap_or_else(|_| Err(FsError::Io(tr("读取结束但没有结果").to_string())));
            let result = match opened {
                Ok((backend, backend_path, mut content)) => {
                    cache_remote_image(&backend, &backend_path, &mut content).await;
                    Ok((backend, backend_path, content))
                }
                Err(error) => Err(error),
            };
            let _ = this.update_in(cx, |this, window, cx| {
                if this.host_generation != host_generation {
                    return;
                }
                if !this.host.spaces.contains_key(&ws_id) {
                    return;
                }
                match result {
                    Ok((backend, backend_path, content)) => {
                        let editor = cx.new(|cx| {
                            EditorPane::new_external(window, cx, &content, backend, backend_path)
                        });
                        editor.update(cx, |editor, cx| {
                            editor.prefetch_remote_markdown_images(cx);
                        });
                        let title = editor.read(cx).title().to_string();
                        let pane_id = this.fresh_id('p');
                        let Some(space) = this.host.spaces.get_mut(&ws_id) else {
                            return;
                        };
                        Self::install_editor(space, pane_id.clone(), editor, window, cx);
                        if !this.place_file_tab(
                            &ws_id,
                            title,
                            pane_id.clone(),
                            PaneKindTag::Editor,
                            cx,
                        ) {
                            if let Some(space) = this.host.spaces.get_mut(&ws_id) {
                                space.panes.remove(&pane_id);
                            }
                            return;
                        }
                        if this.host.active_ws == ws_id {
                            this.focus_active_tab(window, cx);
                        }
                        this.persist_layouts(cx);
                        cx.notify();
                    }
                    Err(error) => {
                        window.push_notification(
                            Notification::error(tr_args(
                                "无法打开文件 {path}：{error}",
                                &[("path", path.to_string()), ("error", error.to_string())],
                            )),
                            cx,
                        );
                    }
                }
            });
        })
        .detach();
    }

    /// Open (or focus) the diff tab for one side of a changed file. Reusing an
    /// existing tab keeps `Ctrl+Shift+R` from stacking refreshes of the same
    /// file, and matches how clicking a SCM row behaves in 0.x.
    pub(crate) fn open_diff(
        &mut self,
        ws_id: &str,
        path: &str,
        orig_path: Option<&str>,
        staged: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.host.spaces.contains_key(ws_id) {
            return;
        }
        let existing = self.host.spaces.get(ws_id).and_then(|space| {
            space.panes.iter().find_map(|(pane_id, pane)| {
                pane.diff()
                    .filter(|diff| {
                        let diff = diff.read(cx);
                        !diff.is_comparison()
                            && diff.path() == path
                            && diff.staged() == staged
                            && diff.orig_path() == orig_path
                    })
                    .map(|diff| (pane_id.clone(), diff.clone()))
            })
        });
        if let Some((pane_id, diff)) = existing {
            let tab_id = self
                .host
                .spaces
                .get(ws_id)
                .and_then(|space| space.layout.pane_tab(&pane_id))
                .map(|tab| tab.id.clone());
            if let Some(tab_id) = tab_id {
                if self.host.active_ws == ws_id {
                    self.activate_pane(&tab_id, &pane_id, window, cx);
                } else if let Some(space) = self.host.spaces.get_mut(ws_id) {
                    space.layout.activate_tab(&tab_id);
                    space.layout.set_active_pane(&tab_id, &pane_id);
                    self.persist_layouts(cx);
                }
            }
            diff.update(cx, |pane, cx| pane.load(cx));
            return;
        }

        let Some(space) = self.host.spaces.get(ws_id) else {
            return;
        };
        let Some(backend) = space.backend.clone() else {
            window.push_notification(
                Notification::info(tr("文件后端仍在连接，请稍后再打开 diff")),
                cx,
            );
            return;
        };
        let diff = cx.new(|cx| {
            DiffPane::new(
                backend,
                path.to_string(),
                orig_path.map(str::to_string),
                staged,
                window,
                cx,
            )
        });
        let title = diff.read(cx).title().to_string();
        let pane_id = self.fresh_id('p');
        let Some(space) = self.host.spaces.get_mut(ws_id) else {
            return;
        };
        Self::install_diff(space, pane_id.clone(), diff, window, cx);
        if !self.place_file_tab(&ws_id, title, pane_id.clone(), PaneKindTag::Diff, cx) {
            if let Some(space) = self.host.spaces.get_mut(ws_id) {
                space.panes.remove(&pane_id);
            }
            return;
        }
        if self.host.active_ws == ws_id {
            self.focus_active_tab(window, cx);
        }
        self.persist_layouts(cx);
        cx.notify();
    }

    /// Open (or focus) the read-only detail view for one commit from the GIT
    /// panel's commit graph.
    pub(crate) fn open_commit(
        &mut self,
        ws_id: &str,
        revision: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.host.spaces.contains_key(ws_id) {
            return;
        }
        let existing = self.host.spaces.get(ws_id).and_then(|space| {
            space.panes.iter().find_map(|(pane_id, pane)| {
                pane.diff()
                    .filter(|diff| diff.read(cx).commit_hash() == Some(revision))
                    .map(|diff| (pane_id.clone(), diff.clone()))
            })
        });
        if let Some((pane_id, diff)) = existing {
            let tab_id = self
                .host
                .spaces
                .get(ws_id)
                .and_then(|space| space.layout.pane_tab(&pane_id))
                .map(|tab| tab.id.clone());
            if let Some(tab_id) = tab_id {
                if self.host.active_ws == ws_id {
                    self.activate_pane(&tab_id, &pane_id, window, cx);
                } else if let Some(space) = self.host.spaces.get_mut(ws_id) {
                    space.layout.activate_tab(&tab_id);
                    space.layout.set_active_pane(&tab_id, &pane_id);
                    self.persist_layouts(cx);
                }
            }
            diff.update(cx, |pane, cx| pane.load(cx));
            return;
        }

        let Some(space) = self.host.spaces.get(ws_id) else {
            return;
        };
        let Some(backend) = space.backend.clone() else {
            window.push_notification(
                Notification::info(tr("文件后端仍在连接，请稍后再打开 diff")),
                cx,
            );
            return;
        };
        let diff = cx.new(|cx| DiffPane::new_commit(backend, revision.to_string(), window, cx));
        let title = diff.read(cx).title().to_string();
        let pane_id = self.fresh_id('p');
        let Some(space) = self.host.spaces.get_mut(ws_id) else {
            return;
        };
        Self::install_diff(space, pane_id.clone(), diff, window, cx);
        if !self.place_file_tab(&ws_id, title, pane_id.clone(), PaneKindTag::Diff, cx) {
            if let Some(space) = self.host.spaces.get_mut(ws_id) {
                space.panes.remove(&pane_id);
            }
            return;
        }
        if self.host.active_ws == ws_id {
            self.focus_active_tab(window, cx);
        }
        self.persist_layouts(cx);
        cx.notify();
    }

    /// Open (or focus) a two-file comparison in the same diff viewer used by
    /// Git changes. The first selected path is the left side and the second is
    /// the right side.
    pub(crate) fn open_file_comparison(
        &mut self,
        ws_id: &str,
        left_path: &str,
        right_path: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.host.spaces.contains_key(ws_id) {
            return;
        }
        let existing = self.host.spaces.get(ws_id).and_then(|space| {
            space.panes.iter().find_map(|(pane_id, pane)| {
                pane.diff()
                    .filter(|diff| diff.read(cx).comparison() == Some((left_path, right_path)))
                    .map(|diff| (pane_id.clone(), diff.clone()))
            })
        });
        if let Some((pane_id, diff)) = existing {
            let tab_id = self
                .host
                .spaces
                .get(ws_id)
                .and_then(|space| space.layout.pane_tab(&pane_id))
                .map(|tab| tab.id.clone());
            if let Some(tab_id) = tab_id {
                if self.host.active_ws == ws_id {
                    self.activate_pane(&tab_id, &pane_id, window, cx);
                } else if let Some(space) = self.host.spaces.get_mut(ws_id) {
                    space.layout.activate_tab(&tab_id);
                    space.layout.set_active_pane(&tab_id, &pane_id);
                    self.persist_layouts(cx);
                }
            }
            diff.update(cx, |pane, cx| pane.load(cx));
            return;
        }

        let Some(space) = self.host.spaces.get(ws_id) else {
            return;
        };
        let Some(backend) = space.backend.clone() else {
            window.push_notification(
                Notification::info(tr("文件后端仍在连接，请稍后再打开 diff")),
                cx,
            );
            return;
        };
        let diff = cx.new(|cx| {
            DiffPane::new_comparison(
                backend,
                left_path.to_string(),
                right_path.to_string(),
                window,
                cx,
            )
        });
        let title = diff.read(cx).title().to_string();
        let pane_id = self.fresh_id('p');
        let Some(space) = self.host.spaces.get_mut(ws_id) else {
            return;
        };
        Self::install_diff(space, pane_id.clone(), diff, window, cx);
        if !self.place_file_tab(&ws_id, title, pane_id.clone(), PaneKindTag::Diff, cx) {
            if let Some(space) = self.host.spaces.get_mut(ws_id) {
                space.panes.remove(&pane_id);
            }
            return;
        }
        if self.host.active_ws == ws_id {
            self.focus_active_tab(window, cx);
        }
        self.persist_layouts(cx);
        cx.notify();
    }
}
