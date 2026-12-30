//! File mutations, overwrite and delete confirmation, transfer and undo.

use super::DeckApp;
use super::files::{file_location_directory, file_paste_dir, normalized_file_paths};
use super::prompt::PromptKind;
use crate::backend::Backend;
use crate::editor::EditorPane;
use crate::file_ops::{
    FileClipboard, FileDrag, FileUndo, FileUndoKind, base_name, copy_name, is_within, join_rel,
    parent_of,
};
use crate::i18n::{tr, tr_args};
use cob_fs::{DeleteOutcome, FsError};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::DialogFooter;
use gpui_kit::component::label::Label;
use gpui_kit::component::notification::Notification;
use gpui_kit::component::WindowExt as _;
use gpui_kit::prelude::*;
use gpui_kit::*;
use std::sync::Arc;

/// How the delete confirmation presents the operation for a workspace.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DeleteDialogMode {
    /// The backend can move entries to its system trash.
    Trash,
    /// Remote workspace without trash support: no trash, permanent delete only.
    RemotePermanent,
    /// Local workspace without a usable system trash.
    LocalPermanent,
}

impl DeleteDialogMode {
    /// Choose by capability, not just by whether the workspace is remote: a
    /// `Server` backend is remote but offers the host's trash.
    fn from_capabilities(remote: bool, can_recycle: bool) -> Self {
        if can_recycle {
            Self::Trash
        } else if remote {
            Self::RemotePermanent
        } else {
            Self::LocalPermanent
        }
    }

    fn offers_trash(self) -> bool {
        matches!(self, Self::Trash)
    }
}

/// First free destination for a copy of `source` into `dir`: the original
/// name when it is free, otherwise `name copy`, `name copy 2`, … A cut never
/// uses this; it must fail instead of replacing a different file.
async fn unique_copy_destination(
    backend: &Backend,
    dir: &str,
    source: &str,
) -> Result<String, FsError> {
    let name = base_name(source);
    for attempt in 0..50 {
        let candidate = if attempt == 0 {
            join_rel(dir, name)
        } else {
            join_rel(dir, &copy_name(name, attempt - 1))
        };
        match backend.exists(&candidate).resolve().await {
            Ok(false) => return Ok(candidate),
            Ok(true) => continue,
            Err(error) => return Err(error),
        }
    }
    Err(FsError::Exists(join_rel(dir, name)))
}

impl DeckApp {
    /// Dirty editor buffers at or below `path`; a delete/rename guard uses
    /// this so an edit is never dropped silently.
    fn dirty_paths_under(&self, ws_id: &str, path: &str, cx: &App) -> Vec<String> {
        self.host
            .spaces
            .get(ws_id)
            .map(|space| {
                space
                    .panes
                    .values()
                    .filter_map(|pane| pane.editor(cx))
                    .filter(|editor| {
                        let editor = editor.read(cx);
                        editor.is_dirty() && is_within(editor.path().as_ref(), path)
                    })
                    .map(|editor| editor.read(cx).path().to_string())
                    .collect()
            })
            .unwrap_or_default()
    }

    pub(super) fn push_undo(&mut self, ws_id: &str, undo: FileUndo) {
        if let Some(space) = self.host.spaces.get_mut(ws_id) {
            space.undo.push(undo);
            if space.undo.len() > 20 {
                space.undo.remove(0);
            }
        }
    }

    fn selected_file_paths(&self) -> Vec<String> {
        self.current_space()
            .map(|space| space.files.selected_paths())
            .unwrap_or_default()
    }

    pub(super) fn copy_selected_file(&mut self, cut: bool, cx: &mut Context<Self>) {
        let paths = self.selected_file_paths();
        if paths.is_empty() {
            return;
        }
        let ws_id = self.host.active_ws.clone();
        self.set_file_clipboard(&ws_id, paths, cut, cx);
    }

    pub(super) fn paste_selected_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ws_id = self.host.active_ws.clone();
        let dir = self
            .current_space()
            .map(|space| {
                let selected = space.files.selected_paths();
                if selected.len() == 1 {
                    let path = &selected[0];
                    file_paste_dir(path, space.files.dirs.contains(path.as_str()))
                } else {
                    String::new()
                }
            })
            .unwrap_or_default();
        self.paste_clipboard(&ws_id, &dir, window, cx);
    }

    pub(super) fn delete_selected_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let paths = self.selected_file_paths();
        if paths.is_empty() {
            return;
        }
        let ws_id = self.host.active_ws.clone();
        self.request_delete_paths(&ws_id, paths, window, cx);
    }

    pub(crate) fn open_file_location(&mut self, ws_id: &str, path: &str, is_dir: bool) {
        let Some(space) = self.host.spaces.get(ws_id) else {
            return;
        };
        if space.is_remote() {
            return;
        }
        let directory = file_location_directory(&space.root, path, is_dir);
        if let Err(error) = crate::platform::open_directory(&directory) {
            log::warn!("open file location {}: {error}", directory.display());
        }
    }

    pub(crate) fn set_file_clipboard(
        &mut self,
        ws_id: &str,
        paths: Vec<String>,
        cut: bool,
        cx: &mut Context<Self>,
    ) {
        let paths = normalized_file_paths(paths);
        if paths.is_empty() {
            return;
        }
        let remote = self.workspace_is_remote(ws_id);
        self.host.file_clipboard = Some(FileClipboard {
            ws: ws_id.to_string(),
            paths,
            cut,
            remote,
        });
        self.refresh_files_panel(cx);
        cx.notify();
    }

    pub(crate) fn begin_new_path(
        &mut self,
        ws_id: &str,
        dir: &str,
        is_dir: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let kind = if is_dir {
            PromptKind::NewDir {
                ws: ws_id.to_string(),
                dir: dir.to_string(),
            }
        } else {
            PromptKind::NewFile {
                ws: ws_id.to_string(),
                dir: dir.to_string(),
            }
        };
        let (title, hint) = if is_dir {
            (tr("新建目录"), tr("目录名（可包含子路径）"))
        } else {
            (tr("新建文件"), tr("文件名（可包含子路径）"))
        };
        self.open_prompt(kind, title, hint, String::new(), window, cx);
    }

    pub(crate) fn begin_rename_path(
        &mut self,
        ws_id: &str,
        from: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_prompt(
            PromptKind::RenameFile {
                ws: ws_id.to_string(),
                from: from.to_string(),
            },
            tr("重命名"),
            tr("新的名称"),
            base_name(from).to_string(),
            window,
            cx,
        );
    }

    fn confirm_delete_dialog(
        &mut self,
        ws_id: &str,
        paths: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(backend) = self.workspace_backend(ws_id) else {
            window.push_notification(Notification::error(tr("工作区还没有文件后端")), cx);
            return;
        };
        if paths.is_empty() {
            return;
        }
        let remote = backend.is_remote();
        let can_recycle = backend.can_recycle();
        let mode = DeleteDialogMode::from_capabilities(remote, can_recycle);
        let this = cx.entity().downgrade();
        let ws_owned = ws_id.to_string();
        let count = paths.len();
        let message = if count == 1 {
            let name = base_name(&paths[0]).to_string();
            match mode {
                DeleteDialogMode::Trash => tr_args("将「{name}」移到回收站？", &[("name", name)]),
                DeleteDialogMode::RemotePermanent => tr_args(
                    "永久删除「{name}」？远程文件没有回收站，此操作不可撤销。",
                    &[("name", name)],
                ),
                DeleteDialogMode::LocalPermanent => tr_args(
                    "系统回收站不可用，将永久删除「{name}」。此操作不可撤销。",
                    &[("name", name)],
                ),
            }
        } else {
            match mode {
                DeleteDialogMode::Trash => tr_args(
                    "将选中的 {count} 项移到回收站？",
                    &[("count", count.to_string())],
                ),
                DeleteDialogMode::RemotePermanent => tr_args(
                    "永久删除选中的 {count} 项？远程文件没有回收站，此操作不可撤销。",
                    &[("count", count.to_string())],
                ),
                DeleteDialogMode::LocalPermanent => tr_args(
                    "系统回收站不可用，将永久删除选中的 {count} 项。此操作不可撤销。",
                    &[("count", count.to_string())],
                ),
            }
        };
        let destructive = tr("永久删除");
        let paths = Arc::new(paths);
        window.open_dialog(cx, move |dialog, _window, _cx| {
            let mut footer = DialogFooter::new().child(
                Button::new("v1-delete-cancel")
                    .label(tr("取消"))
                    .on_click(move |_, window, cx| {
                        window.close_dialog(cx);
                    }),
            );
            if mode.offers_trash() {
                let weak = this.clone();
                let ws = ws_owned.clone();
                let paths = paths.clone();
                footer = footer.child(
                    Button::new("v1-delete-trash")
                        .primary()
                        .label(tr("移到回收站"))
                        .on_click(move |_, window, cx| {
                            window.close_dialog(cx);
                            let weak = weak.clone();
                            let ws = ws.clone();
                            let paths = paths.clone();
                            window.defer(cx, move |window, cx| {
                                let _ = weak.update(cx, |this, cx| {
                                    this.delete_paths_now(&ws, &paths, true, window, cx);
                                });
                            });
                        }),
                );
            }
            let weak = this.clone();
            let ws = ws_owned.clone();
            let paths = paths.clone();
            footer = footer.child(
                Button::new("v1-delete-permanent")
                    .danger()
                    .label(destructive.clone())
                    .on_click(move |_, window, cx| {
                        window.close_dialog(cx);
                        let weak = weak.clone();
                        let ws = ws.clone();
                        let paths = paths.clone();
                        window.defer(cx, move |window, cx| {
                            let _ = weak.update(cx, |this, cx| {
                                this.delete_paths_now(&ws, &paths, false, window, cx);
                            });
                        });
                    }),
            );
            dialog
                .title(tr("删除"))
                .w(px(480.0))
                .child(Label::new(message.clone()).text_sm())
                .footer(footer)
        });
    }

    pub(crate) fn request_delete_paths(
        &mut self,
        ws_id: &str,
        paths: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let paths = normalized_file_paths(paths);
        if paths.is_empty() {
            return;
        }
        let mut dirty = Vec::new();
        for path in &paths {
            for file in self.dirty_paths_under(ws_id, path, cx) {
                if !dirty.contains(&file) {
                    dirty.push(file);
                }
            }
        }
        if !dirty.is_empty() {
            window.push_notification(
                Notification::error(tr_args(
                    "删除前请先保存或关闭：{files}",
                    &[("files", dirty.join(", "))],
                )),
                cx,
            );
            return;
        }
        if window.has_active_dialog(cx) {
            return;
        }
        self.confirm_delete_dialog(ws_id, paths, window, cx);
    }

    fn delete_paths_now(
        &mut self,
        ws_id: &str,
        paths: &[String],
        trash: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(backend) = self.workspace_backend(ws_id) else {
            return;
        };
        let ws = ws_id.to_string();
        let paths = paths.to_vec();
        let host_generation = self.host_generation;
        cx.spawn_in(window, async move |this, cx| {
            let mut deleted = Vec::new();
            let mut failures = Vec::new();
            for path in paths {
                match backend.delete(&path, true, trash).resolve().await {
                    Ok(outcome) => deleted.push((path, outcome)),
                    Err(error) => failures.push((path, error)),
                }
            }
            let _ = this.update_in(cx, |this, window, cx| {
                if this.host_generation != host_generation {
                    return;
                }
                let mut reloads = Vec::new();
                let mut permanently_deleted = Vec::new();
                for (path, outcome) in deleted {
                    if let Some(space) = this.host.spaces.get_mut(&ws) {
                        space.files.forget_subtree(&path);
                    }
                    if matches!(outcome, DeleteOutcome::Recycled) {
                        this.push_undo(
                            &ws,
                            FileUndo {
                                kind: FileUndoKind::Trashed { path: path.clone() },
                                label: tr_args(
                                    "删除 {label}",
                                    &[("label", base_name(&path).to_string())],
                                ),
                            },
                        );
                    } else {
                        permanently_deleted.push(base_name(&path).to_string());
                    }
                    reloads.push(parent_of(&path).to_string());
                }
                for (path, error) in failures {
                    window.push_notification(
                        Notification::error(tr_args(
                            "删除失败：{error}",
                            &[("error", format!("{}: {error}", base_name(&path)))],
                        )),
                        cx,
                    );
                }
                if permanently_deleted.len() == 1 {
                    window.push_notification(
                        Notification::info(tr_args(
                            "已永久删除 {label}",
                            &[("label", permanently_deleted[0].clone())],
                        )),
                        cx,
                    );
                } else if permanently_deleted.len() > 1 {
                    window.push_notification(
                        Notification::info(tr_args(
                            "已永久删除 {count} 项",
                            &[("count", permanently_deleted.len().to_string())],
                        )),
                        cx,
                    );
                }
                reloads.sort();
                reloads.dedup();
                for dir in reloads {
                    this.reload_dir(&ws, &dir, window, cx);
                }
                this.refresh_git(cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn paste_clipboard(
        &mut self,
        ws_id: &str,
        dir: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(clipboard) = self.host.file_clipboard.clone() else {
            window.push_notification(Notification::info(tr("剪贴板是空的")), cx);
            return;
        };
        if clipboard.ws != ws_id {
            window.push_notification(
                Notification::error(tr("剪贴板来自另一个工作区，路径含义不同，不能粘贴")),
                cx,
            );
            return;
        }
        if clipboard.remote != self.workspace_is_remote(ws_id) {
            window.push_notification(
                Notification::error(tr("剪贴板属于另一个后端，不能跨本机与远程粘贴")),
                cx,
            );
            return;
        }
        if self.host.spaces.get(ws_id).is_some_and(|space| {
            clipboard.paths.iter().any(|source| {
                (source.is_empty() || space.files.dirs.contains(source)) && is_within(dir, source)
            })
        }) {
            window.push_notification(Notification::error(tr("不能把目录移动到自身内部")), cx);
            return;
        }
        self.spawn_transfer(ws_id, clipboard.paths, dir, clipboard.cut, window, cx);
    }

    pub(crate) fn drop_file(
        &mut self,
        ws_id: &str,
        drag: &FileDrag,
        target_dir: &str,
        copy: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if drag.ws != ws_id {
            window.push_notification(Notification::error(tr("拖动来自另一个工作区，已忽略")), cx);
            return;
        }
        if drag.remote != self.workspace_is_remote(ws_id) {
            window.push_notification(
                Notification::error(tr("不能在本机与远程工作区之间拖动文件")),
                cx,
            );
            return;
        }
        let moving_into_self = self.host.spaces.get(ws_id).is_some_and(|space| {
            drag.paths.iter().any(|source| {
                (source.is_empty() || space.files.dirs.contains(source))
                    && is_within(target_dir, source)
            })
        });
        if moving_into_self {
            window.push_notification(Notification::error(tr("不能把目录移动到自身内部")), cx);
            return;
        }
        self.spawn_transfer(ws_id, drag.paths.clone(), target_dir, !copy, window, cx);
    }

    /// Move or copy `sources` into `target_dir`; used by both Paste and a
    /// FILES drop. The destination of a copy is made unique, while a cut must
    /// not overwrite anything.
    fn spawn_transfer(
        &mut self,
        ws_id: &str,
        sources: Vec<String>,
        target_dir: &str,
        cut: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let sources = normalized_file_paths(sources);
        if sources.is_empty() {
            return;
        }
        let Some(backend) = self.workspace_backend(ws_id) else {
            window.push_notification(Notification::error(tr("工作区还没有文件后端")), cx);
            return;
        };
        let ws = ws_id.to_string();
        let target = target_dir.to_string();
        let host_generation = self.host_generation;
        cx.spawn_in(window, async move |this, cx| {
            let mut moves: Vec<(String, String)> = Vec::new();
            let mut copies: Vec<String> = Vec::new();
            let mut reloads: Vec<String> = Vec::new();
            let mut errors: Vec<String> = Vec::new();
            for source in sources {
                let dest = if cut {
                    join_rel(&target, base_name(&source))
                } else {
                    match unique_copy_destination(&backend, &target, &source).await {
                        Ok(dest) => dest,
                        Err(error) => {
                            errors.push(format!("{}：{error}", base_name(&source)));
                            continue;
                        }
                    }
                };
                if dest == source {
                    continue;
                }
                let source_parent = parent_of(&source).to_string();
                let result = if cut {
                    backend.rename(&source, &dest).resolve().await
                } else {
                    backend.copy(&source, &dest).resolve().await
                };
                match result {
                    Ok(()) => {
                        if cut {
                            moves.push((source, dest.clone()));
                        } else {
                            copies.push(dest.clone());
                        }
                        reloads.push(parent_of(&dest).to_string());
                        if source_parent != parent_of(&dest) {
                            reloads.push(source_parent);
                        }
                    }
                    Err(error) => errors.push(format!("{}：{error}", base_name(&source))),
                }
            }
            let _ = this.update_in(cx, |this, window, cx| {
                if this.host_generation != host_generation {
                    return;
                }
                if let Some(space) = this.host.spaces.get_mut(&ws) {
                    for (from, to) in &moves {
                        space.files.rename_prefix(from, to);
                    }
                }
                for (from, to) in &moves {
                    this.retarget_editors(&ws, from, to, cx);
                    this.push_undo(
                        &ws,
                        FileUndo {
                            kind: FileUndoKind::Rename {
                                from: from.clone(),
                                to: to.clone(),
                            },
                            label: tr_args("移动 {name}", &[("name", base_name(to).to_string())]),
                        },
                    );
                }
                for dest in &copies {
                    this.push_undo(
                        &ws,
                        FileUndo {
                            kind: FileUndoKind::Copied { to: dest.clone() },
                            label: tr_args("复制 {name}", &[("name", base_name(dest).to_string())]),
                        },
                    );
                }
                if cut {
                    this.host.file_clipboard = None;
                }
                reloads.sort();
                reloads.dedup();
                for dir in reloads {
                    this.reload_dir(&ws, &dir, window, cx);
                }
                this.refresh_git(cx);
                for error in errors {
                    window.push_notification(
                        Notification::error(tr_args(
                            "操作失败：{error}",
                            &[("error", error.to_string())],
                        )),
                        cx,
                    );
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Point every editor whose path is inside `from` at `to` and update the
    /// tab titles that follow.
    pub(super) fn retarget_editors(
        &mut self,
        ws_id: &str,
        from: &str,
        to: &str,
        cx: &mut Context<Self>,
    ) {
        let Some(space) = self.host.spaces.get_mut(ws_id) else {
            return;
        };
        let editors: Vec<(String, Entity<EditorPane>)> = space
            .panes
            .iter()
            .filter_map(|(pane_id, pane)| {
                pane.editor(cx)
                    .map(|editor| (pane_id.clone(), editor.clone()))
            })
            .collect();
        let mut renamed = Vec::new();
        for (pane_id, editor) in editors {
            if editor.update(cx, |pane, cx| pane.retarget(from, to, cx)) {
                let title = editor.read(cx).title().to_string();
                if let Some(tab) = space.layout.pane_tab(&pane_id) {
                    renamed.push((tab.id.clone(), title));
                }
            }
        }
        for (tab_id, title) in renamed {
            space.layout.rename_tab(&tab_id, title);
        }
    }

    pub(crate) fn undo_file_op(
        &mut self,
        ws_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(undo) = self
            .host
            .spaces
            .get_mut(ws_id)
            .and_then(|space| space.undo.pop())
        else {
            window.push_notification(Notification::info(tr("没有可撤销的文件操作")), cx);
            return;
        };
        // Undoing a delete or copy removes/restores the entry on disk, so a
        // dirty buffer there must not be discarded.
        let target = match &undo.kind {
            FileUndoKind::Copied { to } | FileUndoKind::Created { path: to } => Some(to.clone()),
            FileUndoKind::Trashed { path } => Some(path.clone()),
            FileUndoKind::Rename { .. } => None,
        };
        if let Some(target) = target {
            let dirty = self.dirty_paths_under(ws_id, &target, cx);
            if !dirty.is_empty() {
                if let Some(space) = self.host.spaces.get_mut(ws_id) {
                    space.undo.push(undo);
                }
                window.push_notification(
                    Notification::error(tr_args(
                        "撤销会影响未保存的文件：{files}",
                        &[("files", dirty.join(", "))],
                    )),
                    cx,
                );
                return;
            }
        }
        let Some(backend) = self.workspace_backend(ws_id) else {
            return;
        };
        let ws = ws_id.to_string();
        let kind = undo.kind.clone();
        let host_generation = self.host_generation;
        cx.spawn_in(window, async move |this, cx| {
            let result: Result<(), FsError> = match &kind {
                FileUndoKind::Rename { from, to } => backend.rename(to, from).resolve().await,
                FileUndoKind::Copied { to } | FileUndoKind::Created { path: to } => {
                    backend.delete(to, true, false).resolve().await.map(|_| ())
                }
                FileUndoKind::Trashed { path } => backend.restore_trash(path).resolve().await,
            };
            let _ = this.update_in(cx, |this, window, cx| {
                if this.host_generation != host_generation {
                    return;
                }
                match result {
                    Ok(()) => {
                        match &kind {
                            FileUndoKind::Rename { from, to } => {
                                if let Some(space) = this.host.spaces.get_mut(&ws) {
                                    space.files.rename_prefix(to, from);
                                }
                                this.retarget_editors(&ws, to, from, cx);
                                this.reload_dir(&ws, parent_of(to), window, cx);
                                if parent_of(to) != parent_of(from) {
                                    this.reload_dir(&ws, parent_of(from), window, cx);
                                }
                            }
                            FileUndoKind::Copied { to } | FileUndoKind::Created { path: to } => {
                                if let Some(space) = this.host.spaces.get_mut(&ws) {
                                    space.files.forget_subtree(to);
                                }
                                this.reload_dir(&ws, parent_of(to), window, cx);
                            }
                            FileUndoKind::Trashed { path } => {
                                if let Some(space) = this.host.spaces.get_mut(&ws) {
                                    space.files.forget_subtree(path);
                                }
                                this.reload_dir(&ws, parent_of(path), window, cx);
                            }
                        }
                        this.refresh_git(cx);
                        cx.notify();
                    }
                    Err(error) => window.push_notification(
                        Notification::error(tr_args(
                            "撤销失败：{error}",
                            &[("error", error.to_string())],
                        )),
                        cx,
                    ),
                }
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod delete_dialog_tests {
    use super::DeleteDialogMode;

    #[test]
    fn delete_dialog_mode_matrix_covers_local_and_remote_capabilities() {
        // Local backend with a usable system trash.
        assert_eq!(
            DeleteDialogMode::from_capabilities(false, true),
            DeleteDialogMode::Trash
        );
        // Local backend without a usable system trash.
        assert_eq!(
            DeleteDialogMode::from_capabilities(false, false),
            DeleteDialogMode::LocalPermanent
        );
        // Remote workspace without trash support: remote and no trash capability.
        assert_eq!(
            DeleteDialogMode::from_capabilities(true, false),
            DeleteDialogMode::RemotePermanent
        );
        // Server backend: remote flag is true, but the host offers trash.
        assert_eq!(
            DeleteDialogMode::from_capabilities(true, true),
            DeleteDialogMode::Trash
        );
    }

    #[test]
    fn only_trash_mode_offers_the_recycle_action() {
        assert!(DeleteDialogMode::Trash.offers_trash());
        assert!(!DeleteDialogMode::RemotePermanent.offers_trash());
        assert!(!DeleteDialogMode::LocalPermanent.offers_trash());
    }
}
