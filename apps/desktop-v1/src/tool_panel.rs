//! gpui-kit DockArea panels backed by snapshots of the active workspace.
//!
//! A panel never updates `DeckApp` while rendering. It reads its own snapshot
//! and reaches the shell through a weak handle only from input handlers, which
//! keeps DockArea's child rendering outside the root entity's active update.

use std::collections::HashSet;

use cob_fs::FindHit;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, IndexPath, Sizable as _, StyledExt as _,
    button::{Button, ButtonVariants as _, DropdownButton},
    dock::{BasePanel, Panel, PanelEvent},
    empty::{Empty, EmptyDescription, EmptyHeader, EmptyTitle},
    h_flex,
    input::{Input, InputState},
    label::Label,
    list::{List, ListDelegate, ListItem, ListState},
    menu::PopupMenuItem,
    tree::{Tree, TreeEntry, TreeState},
    v_flex,
};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, ClipboardItem, Context, Entity, EventEmitter, FocusHandle, Focusable, Render,
    SharedString, WeakEntity, Window, div, px,
};

use crate::app::{
    CopySelectedFile, CutSelectedFile, DeckApp, DeleteSelectedFile, PasteSelectedFile, ToolKind,
};
use crate::file_ops::{FileClipboard, FileDrag, FileDragGhost, clipboard_path, parent_of};
use crate::i18n::{tr, tr_args};
use crate::search_model::{ContentFileRow, SearchMode};

const GIT_GRAPH_HEIGHT: f32 = 180.0;

#[derive(Clone)]
pub(crate) struct FilesToolData {
    pub ws_id: String,
    pub root: String,
    pub tree: Entity<TreeState>,
    pub dirs: HashSet<String>,
    /// The window's file clipboard, so Paste is disabled when it holds a path
    /// from another backend.
    pub clipboard: Option<FileClipboard>,
    /// The label of the newest undoable mutation, if any.
    pub undo_label: Option<SharedString>,
    /// This workspace's backend is SFTP; drags and clipboard entries from the
    /// other backend are refused by the shell.
    pub remote: bool,
}

#[derive(Clone)]
pub(crate) struct SearchToolData {
    pub ws_id: String,
    pub input: Entity<InputState>,
    pub mode: SearchMode,
    pub status: SharedString,
    pub error: Option<SharedString>,
    /// File-name matches, painted when `mode == Names`.
    pub hits: Vec<FindHit>,
    /// Grouped content matches, painted when `mode == Content`.
    pub files: Vec<ContentFileRow>,
}

#[derive(Clone)]
pub(crate) struct GitToolFile {
    pub path: String,
    pub code: char,
    pub orig_path: Option<String>,
    /// The row belongs to the staged section; clicking opens the HEAD → index
    /// diff instead of the index → working-tree one.
    pub staged: bool,
}

#[derive(Clone)]
pub(crate) struct GitToolCommit {
    pub hash: String,
    pub date: String,
    pub subject: String,
}

#[derive(Clone)]
pub(crate) struct GitToolData {
    pub ws_id: String,
    pub repo: bool,
    pub branch: SharedString,
    pub ahead: u32,
    pub behind: u32,
    pub commits: Vec<GitToolCommit>,
    pub files: Vec<GitToolFile>,
    pub error: Option<SharedString>,
    /// The commit-message input; Enter in it commits.
    pub message: Entity<InputState>,
    pub committing: bool,
    pub message_error: Option<SharedString>,
}

#[derive(Default)]
struct GitCommitList {
    commits: Vec<GitToolCommit>,
    selected: Option<IndexPath>,
}

impl GitCommitList {
    fn set_commits(&mut self, commits: Vec<GitToolCommit>) {
        self.commits = commits;
        self.selected = None;
    }
}

impl ListDelegate for GitCommitList {
    type Item = ListItem;

    fn items_count(&self, _section: usize, _cx: &App) -> usize {
        self.commits.len()
    }

    fn render_item(
        &mut self,
        ix: IndexPath,
        _window: &mut Window,
        cx: &mut Context<ListState<Self>>,
    ) -> Option<Self::Item> {
        let commit = self.commits.get(ix.row)?;
        let muted = cx.theme().muted_foreground;
        Some(
            ListItem::new(ix)
                .h(px(30.0))
                .px_3()
                .child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .gap_2()
                        .items_center()
                        .child(
                            Label::new(commit.hash.clone())
                                .id(("v1-git-commit-hash", ix.row))
                                .text_xs()
                                .font_semibold()
                                .text_color(cx.theme().foreground),
                        )
                        .child(
                            Label::new(commit.subject.clone())
                                .id(("v1-git-commit-subject", ix.row))
                                .flex_1()
                                .min_w_0()
                                .text_xs()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis(),
                        )
                        .child(
                            Label::new(commit.date.clone())
                                .id(("v1-git-commit-date", ix.row))
                                .flex_shrink_0()
                                .text_xs()
                                .text_color(muted),
                        ),
                )
                .selected(self.selected == Some(ix)),
        )
    }

    fn set_selected_index(
        &mut self,
        ix: Option<IndexPath>,
        _window: &mut Window,
        cx: &mut Context<ListState<Self>>,
    ) {
        self.selected = ix;
        cx.notify();
    }

    fn render_empty(
        &mut self,
        _window: &mut Window,
        _cx: &mut Context<ListState<Self>>,
    ) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .child(Label::new(tr("没有提交")).id("v1-git-no-commits"))
    }
}

pub struct ToolPanel {
    owner: WeakEntity<DeckApp>,
    kind: ToolKind,
    focus_handle: FocusHandle,
    files: Option<FilesToolData>,
    search: Option<SearchToolData>,
    git: Option<GitToolData>,
    git_commits: Option<Entity<ListState<GitCommitList>>>,
    git_graph_open: bool,
    git_staged_collapsed: bool,
    git_changes_collapsed: bool,
}

impl ToolPanel {
    pub fn new(
        owner: WeakEntity<DeckApp>,
        kind: ToolKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let git_commits = matches!(kind, ToolKind::Git)
            .then(|| cx.new(|cx| ListState::new(GitCommitList::default(), window, cx)));
        Self {
            owner,
            kind,
            focus_handle: cx.focus_handle(),
            files: None,
            search: None,
            git: None,
            git_commits,
            git_graph_open: true,
            git_staged_collapsed: false,
            git_changes_collapsed: false,
        }
    }

    pub fn set_files(&mut self, data: FilesToolData, cx: &mut Context<Self>) {
        self.files = Some(data);
        cx.notify();
    }

    pub fn set_search(&mut self, data: SearchToolData, cx: &mut Context<Self>) {
        self.search = Some(data);
        cx.notify();
    }

    pub fn set_git(&mut self, data: GitToolData, cx: &mut Context<Self>) {
        if let Some(list) = &self.git_commits {
            let commits = data.commits.clone();
            list.update(cx, |list, cx| {
                list.delegate_mut().set_commits(commits);
                cx.notify();
            });
        }
        self.git = Some(data);
        cx.notify();
    }

    /// Drop the painted data. Used when the window switches to a host with no
    /// live workspace, so the previous host's rows cannot be clicked.
    pub fn clear(&mut self, cx: &mut Context<Self>) {
        self.files = None;
        self.search = None;
        self.git = None;
        if let Some(list) = &self.git_commits {
            list.update(cx, |list, cx| {
                list.delegate_mut().set_commits(Vec::new());
                cx.notify();
            });
        }
        cx.notify();
    }

    fn files_panel(&self, _cx: &mut Context<Self>) -> AnyElement {
        let Some(data) = &self.files else {
            return div().size_full().into_any_element();
        };
        let weak = self.owner.clone();
        let dirs = data.dirs.clone();
        let ws_id = data.ws_id.clone();
        let workspace_root = data.root.clone();
        let tree = data.tree.clone();
        let remote = data.remote;
        let clipboard = data.clipboard.clone();
        let undo_label = data.undo_label.clone();

        // The two closures below both need the row data; clone before moving
        // each into its closure.
        let row_dirs = dirs.clone();
        let row_weak = weak.clone();
        let row_ws = ws_id.clone();
        let menu_weak = weak.clone();
        let menu_ws = ws_id.clone();

        let undo_button = undo_label.map(|label| {
            let weak = weak.clone();
            let ws = ws_id.clone();
            h_flex()
                .px_2()
                .py_1()
                .child(
                    Button::new("v1-files-undo")
                        .ghost()
                        .xsmall()
                        .icon(Icon::new(gpui_kit::assets::IconName::Undo2))
                        .label(tr_args("撤销：{label}", &[("label", label.to_string())]))
                        .on_click(move |_, window, cx| {
                            let weak = weak.clone();
                            let ws = ws.clone();
                            window.defer(cx, move |window, cx| {
                                let _ = weak.update(cx, |this, cx| {
                                    this.undo_file_op(&ws, window, cx);
                                });
                            });
                        }),
                )
                .into_any_element()
        });

        let tree_element = Tree::new(
            &tree,
            move |_ix, entry: &TreeEntry, selected, _window, cx| {
                let path = entry.item().id.to_string();
                // The tree's root row has the empty id; it is a directory even
                // though only its children are listed in `dirs`.
                let is_dir = path.is_empty() || row_dirs.contains(&path);
                let icon = if is_dir {
                    if entry.is_expanded() {
                        gpui_kit::assets::IconName::FolderOpen
                    } else {
                        gpui_kit::assets::IconName::Folder
                    }
                } else if has_code_extension(&entry.item().label) {
                    gpui_kit::assets::IconName::FileCode
                } else {
                    gpui_kit::assets::IconName::FileText
                };
                let color = if is_dir {
                    cx.theme().primary
                } else {
                    cx.theme().muted_foreground
                };
                let weak = row_weak.clone();
                let ws_id = row_ws.clone();
                let path_for_click = path.clone();
                let drag = FileDrag {
                    ws: ws_id.clone(),
                    path: path.clone(),
                    label: entry.item().label.clone(),
                    is_dir,
                    remote,
                };
                let drop_target = if is_dir {
                    path.clone()
                } else {
                    parent_of(&path).to_string()
                };
                let drop_weak = row_weak.clone();
                let drop_ws = row_ws.clone();
                ListItem::new(entry.item().id.clone())
                    .selected(selected)
                    .h(px(26.0))
                    .pl(px(10.0 + entry.depth() as f32 * 14.0))
                    .child(
                        h_flex()
                            .w_full()
                            .gap_2()
                            .items_center()
                            .child(Icon::new(icon).xsmall().text_color(color))
                            .child(Label::new(entry.item().label.clone()).text_xs()),
                    )
                    .on_drag(drag, |drag, _, _, cx| {
                        cx.new(|_| FileDragGhost {
                            label: drag.label.clone(),
                        })
                    })
                    .on_drop::<FileDrag>(move |drag, window, cx| {
                        let copy = window.modifiers().control || window.modifiers().platform;
                        let weak = drop_weak.clone();
                        let ws = drop_ws.clone();
                        let target = drop_target.clone();
                        let drag = drag.clone();
                        window.defer(cx, move |window, cx| {
                            let _ = weak.update(cx, |this, cx| {
                                this.drop_file(&ws, &drag, &target, copy, window, cx);
                            });
                        });
                    })
                    .on_click(move |_, window, cx| {
                        let ws_id = ws_id.clone();
                        let path = path_for_click.clone();
                        let weak = weak.clone();
                        window.defer(cx, move |window, cx| {
                            let _ = weak.update(cx, |this, cx| {
                                this.activate_path(&ws_id, &path, is_dir, window, cx);
                            });
                        });
                    })
            },
        )
        .context_menu(move |_ix, entry: &TreeEntry, menu, window, cx| {
            let path = entry.item().id.to_string();
            let is_dir = path.is_empty() || dirs.contains(&path);
            let target_dir = if is_dir {
                path.clone()
            } else {
                parent_of(&path).to_string()
            };
            let root = path.is_empty();
            let can_paste = clipboard.as_ref().is_some_and(|clipboard| {
                clipboard.remote == remote && clipboard.ws == menu_ws && !clipboard.paths.is_empty()
            });

            let mut menu = menu;

            // New file / new directory land in the clicked directory, or in
            // the parent of a clicked file.
            for (label, is_new_dir, icon) in [
                (tr("新建文件"), false, gpui_kit::assets::IconName::FilePlus),
                (tr("新建目录"), true, gpui_kit::assets::IconName::FolderPlus),
            ] {
                let weak = menu_weak.clone();
                let ws = menu_ws.clone();
                let dir = target_dir.clone();
                menu = menu.item(PopupMenuItem::new(label).icon(Icon::new(icon)).on_click(
                    move |_, window, cx| {
                        let weak = weak.clone();
                        let ws = ws.clone();
                        let dir = dir.clone();
                        window.defer(cx, move |window, cx| {
                            let _ = weak.update(cx, |this, cx| {
                                this.begin_new_path(&ws, &dir, is_new_dir, window, cx);
                            });
                        });
                    },
                ));
            }

            menu = menu.item(PopupMenuItem::separator());

            for (label, cut) in [(tr("复制"), false), (tr("剪切"), true)] {
                let weak = menu_weak.clone();
                let ws = menu_ws.clone();
                let path = path.clone();
                menu = menu.item(
                    PopupMenuItem::new(label)
                        .disabled(root)
                        .action(if cut {
                            Box::new(CutSelectedFile)
                        } else {
                            Box::new(CopySelectedFile)
                        })
                        .on_click(move |_, window, cx| {
                            let weak = weak.clone();
                            let ws = ws.clone();
                            let path = path.clone();
                            window.defer(cx, move |_window, cx| {
                                let _ = weak.update(cx, |this, cx| {
                                    this.set_file_clipboard(&ws, &path, cut, cx);
                                });
                            });
                        }),
                );
            }

            {
                let weak = menu_weak.clone();
                let ws = menu_ws.clone();
                let dir = target_dir.clone();
                menu = menu.item(
                    PopupMenuItem::new(tr("粘贴"))
                        .disabled(!can_paste)
                        .action(Box::new(PasteSelectedFile))
                        .on_click(move |_, window, cx| {
                            let weak = weak.clone();
                            let ws = ws.clone();
                            let dir = dir.clone();
                            window.defer(cx, move |window, cx| {
                                let _ = weak.update(cx, |this, cx| {
                                    this.paste_clipboard(&ws, &dir, window, cx);
                                });
                            });
                        }),
                );
            }

            menu = menu.item(PopupMenuItem::separator());

            {
                let weak = menu_weak.clone();
                let ws = menu_ws.clone();
                let path = path.clone();
                menu = menu.item(
                    PopupMenuItem::new(tr("重命名…"))
                        .icon(Icon::new(gpui_kit::assets::IconName::Pencil))
                        .disabled(root)
                        .on_click(move |_, window, cx| {
                            let weak = weak.clone();
                            let ws = ws.clone();
                            let path = path.clone();
                            window.defer(cx, move |window, cx| {
                                let _ = weak.update(cx, |this, cx| {
                                    this.begin_rename_path(&ws, &path, window, cx);
                                });
                            });
                        }),
                );
            }
            for (label, relative) in [(tr("复制路径"), false), (tr("复制相对路径"), true)]
            {
                let root_entry = path.is_empty();
                let root = workspace_root.clone();
                let path = path.clone();
                menu = menu.item(
                    PopupMenuItem::new(label)
                        .icon(Icon::new(gpui_kit::assets::IconName::Copy))
                        .disabled(root_entry && relative)
                        .on_click(move |_, _window, cx| {
                            let text = clipboard_path(&root, remote, &path, relative);
                            cx.write_to_clipboard(ClipboardItem::new_string(text));
                        }),
                );
            }
            if !remote {
                let weak = menu_weak.clone();
                let ws = menu_ws.clone();
                let path = path.clone();
                menu = menu.item(
                    PopupMenuItem::new(tr("打开文件位置"))
                        .icon(Icon::new(gpui_kit::assets::IconName::FolderOpen))
                        .on_click(move |_, window, cx| {
                            let weak = weak.clone();
                            let ws = ws.clone();
                            let path = path.clone();
                            window.defer(cx, move |_window, cx| {
                                let _ = weak.update(cx, |this, cx| {
                                    this.open_file_location(&ws, &path, is_dir);
                                    cx.notify();
                                });
                            });
                        }),
                );
            }
            {
                let weak = menu_weak.clone();
                let ws = menu_ws.clone();
                let path = path.clone();
                menu = menu.item(
                    PopupMenuItem::element(move |_, cx| {
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .justify_between()
                            .child(tr("删除…"))
                            .child(
                                Label::new("Del")
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground),
                            )
                    })
                    .icon(Icon::new(gpui_kit::assets::IconName::Trash))
                    .disabled(root)
                    .action(Box::new(DeleteSelectedFile))
                    .on_click(move |_, window, cx| {
                        let weak = weak.clone();
                        let ws = ws.clone();
                        let path = path.clone();
                        window.defer(cx, move |window, cx| {
                            let _ = weak.update(cx, |this, cx| {
                                this.request_delete_path(&ws, &path, window, cx);
                            });
                        });
                    }),
                );
            }

            menu = menu.item(PopupMenuItem::separator());

            {
                let weak = menu_weak.clone();
                let ws = menu_ws.clone();
                let dir = target_dir.clone();
                menu = menu.item(
                    PopupMenuItem::new(tr("刷新"))
                        .icon(Icon::new(gpui_kit::assets::IconName::RefreshCw))
                        .on_click(move |_, window, cx| {
                            let weak = weak.clone();
                            let ws = ws.clone();
                            let dir = dir.clone();
                            window.defer(cx, move |window, cx| {
                                let _ = weak.update(cx, |this, cx| {
                                    this.reload_dir(&ws, &dir, window, cx);
                                });
                            });
                        }),
                );
            }

            let _ = (window, cx);
            menu
        });

        v_flex()
            .size_full()
            .children(undo_button)
            .child(div().flex_1().min_h_0().py_2().child(tree_element))
            .into_any_element()
    }

    fn search_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(data) = &self.search else {
            return div().size_full().into_any_element();
        };
        let muted = cx.theme().muted_foreground;
        let accent = cx.theme().accent;
        let danger = cx.theme().danger;
        let weak = self.owner.clone();
        let ws_id = data.ws_id.clone();
        let input = data.input.clone();
        let mode = data.mode;

        let mode_button = |label: SharedString, target: SearchMode, id: &'static str| {
            let weak = weak.clone();
            let button = Button::new(id)
                .xsmall()
                .label(label)
                .on_click(move |_, window, cx| {
                    let weak = weak.clone();
                    window.defer(cx, move |window, cx| {
                        let _ = weak.update(cx, |this, cx| {
                            this.set_search_mode(target, window, cx);
                        });
                    });
                });
            if mode == target {
                button.primary()
            } else {
                button.ghost()
            }
        };

        let mut results = v_flex()
            .id("v1-search-hits")
            .flex_1()
            .min_h_0()
            .gap_1()
            .overflow_y_scroll();

        match mode {
            SearchMode::Names => {
                results = results.children(data.hits.iter().enumerate().map(|(ix, hit)| {
                    let weak = weak.clone();
                    let ws_id = ws_id.clone();
                    let path = hit.path.clone();
                    let name = hit.name.clone();
                    let folder = hit.path.rsplit_once('/').map(|(f, _)| f.to_string());
                    v_flex()
                        .id(("v1-hit", ix))
                        .px_2()
                        .py_1()
                        .gap_0p5()
                        .rounded_md()
                        .hover(move |this| this.bg(accent))
                        .cursor_pointer()
                        .child(
                            Label::new(folder.unwrap_or_default())
                                .text_xs()
                                .text_color(muted),
                        )
                        .child(
                            h_flex()
                                .gap_1()
                                .items_center()
                                .child(Icon::new(gpui_kit::assets::IconName::FileCode).xsmall())
                                .child(Label::new(name).text_sm()),
                        )
                        .on_click(move |_, window, cx| {
                            let ws_id = ws_id.clone();
                            let path = path.clone();
                            let weak = weak.clone();
                            window.defer(cx, move |window, cx| {
                                let _ = weak.update(cx, |this, cx| {
                                    this.open_file(&ws_id, &path, window, cx);
                                });
                            });
                        })
                }));
            }
            SearchMode::Content => {
                for (file_ix, file) in data.files.iter().enumerate() {
                    let weak = weak.clone();
                    let ws_id = ws_id.clone();
                    let path = file.path.clone();
                    let name = file.name().to_string();
                    let folder = file.folder().to_string();
                    let count = file.hits.len();
                    results = results.child(
                        v_flex()
                            .id(("v1-search-file", file_ix))
                            .px_2()
                            .pt_2()
                            .gap_0p5()
                            .child(
                                Label::new(if folder.is_empty() {
                                    name.clone()
                                } else {
                                    format!("{folder}/{name}")
                                })
                                .text_xs()
                                .font_semibold(),
                            )
                            .child(
                                Label::new(tr_args(
                                    "{count} 个匹配",
                                    &[("count", count.to_string())],
                                ))
                                .text_xs()
                                .text_color(muted),
                            )
                            .on_click({
                                // The rows below still need `weak` and
                                // `ws_id` for their own handlers, so the
                                // click closure captures copies.
                                let weak = weak.clone();
                                let ws_id = ws_id.clone();
                                let path = path.clone();
                                move |_, window, cx| {
                                    let ws_id = ws_id.clone();
                                    let path = path.clone();
                                    let weak = weak.clone();
                                    window.defer(cx, move |window, cx| {
                                        let _ = weak.update(cx, |this, cx| {
                                            this.open_file(&ws_id, &path, window, cx);
                                        });
                                    });
                                }
                            }),
                    );
                    let rows: Vec<_> = file
                        .hits
                        .iter()
                        .enumerate()
                        .map(|(hit_ix, hit)| {
                            let weak = weak.clone();
                            let ws_id = ws_id.clone();
                            let path = file.path.clone();
                            let preview = hit.preview.clone();
                            let line = hit.line;
                            h_flex()
                                .id(("v1-search-hit", file_ix * 1000 + hit_ix))
                                .px_2()
                                .py_0p5()
                                .gap_2()
                                .items_center()
                                .rounded_md()
                                .hover(move |this| this.bg(accent))
                                .cursor_pointer()
                                .child(Label::new(line.to_string()).text_xs().text_color(muted))
                                .child(
                                    Label::new(preview)
                                        .text_xs()
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_ellipsis(),
                                )
                                .on_click(move |_, window, cx| {
                                    let ws_id = ws_id.clone();
                                    let path = path.clone();
                                    let weak = weak.clone();
                                    window.defer(cx, move |window, cx| {
                                        let _ = weak.update(cx, |this, cx| {
                                            this.open_file(&ws_id, &path, window, cx);
                                        });
                                    });
                                })
                                .into_any_element()
                        })
                        .collect();
                    results = results.child(v_flex().gap_0p5().children(rows));
                }
            }
        }

        v_flex()
            .size_full()
            .p_3()
            .gap_2()
            .child(Input::new(&input))
            .child(
                h_flex()
                    .gap_1()
                    .items_center()
                    .child(mode_button(
                        SearchMode::Names.label().into(),
                        SearchMode::Names,
                        "v1-search-mode-names",
                    ))
                    .child(mode_button(
                        SearchMode::Content.label().into(),
                        SearchMode::Content,
                        "v1-search-mode-content",
                    )),
            )
            .child(Label::new(data.status.clone()).text_xs().text_color(muted))
            .children(
                data.error
                    .as_ref()
                    .map(|error| Label::new(error.clone()).text_xs().text_color(danger)),
            )
            .child(results)
            .into_any_element()
    }

    fn git_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(data) = &self.git else {
            return div().size_full().into_any_element();
        };
        let muted = cx.theme().muted_foreground;
        let border = cx.theme().border;
        let success = cx.theme().success;
        let danger = cx.theme().danger;
        let warning = cx.theme().warning;
        let weak = self.owner.clone();
        let ws_id = data.ws_id.clone();
        let branch = data.branch.clone();
        let ahead = data.ahead;
        let behind = data.behind;
        let commit_count = data.commits.len();
        let message = data.message.clone();
        let committing = data.committing;
        let graph_open = self.git_graph_open;
        let commit_list = self.git_commits.as_ref();

        let staged: Vec<&GitToolFile> = data.files.iter().filter(|file| file.staged).collect();
        let changes: Vec<&GitToolFile> = data.files.iter().filter(|file| !file.staged).collect();

        let rows =
            |files: &[&GitToolFile], section_staged: bool| {
                files
                    .iter()
                    .enumerate()
                    .map(|(ix, file)| {
                        let color = match file.code {
                            'A' | 'U' | '?' => success,
                            'D' => danger,
                            '!' => danger,
                            _ => warning,
                        };
                        let weak = weak.clone();
                        let ws_id = ws_id.clone();
                        let path = file.path.clone();
                        let orig_path = file.orig_path.clone();
                        let action_weak = weak.clone();
                        let action_ws = ws_id.clone();
                        let action_path = path.clone();
                        let action_orig_path = orig_path.clone();
                        ListItem::new(SharedString::from(format!(
                            "v1-git-row-{}-{ix}",
                            if section_staged { "staged" } else { "changes" }
                        )))
                        .h(px(30.0))
                        .px_3()
                        .child(
                            h_flex()
                                .w_full()
                                .gap_2()
                                .items_center()
                                .child(
                                    Label::new(file.code.to_string())
                                        .flex_shrink_0()
                                        .text_xs()
                                        .text_color(color),
                                )
                                .child(
                                    Icon::new(gpui_kit::assets::IconName::FileText)
                                        .xsmall()
                                        .text_color(muted),
                                )
                                .child(
                                    Label::new(file.path.clone())
                                        .flex_1()
                                        .min_w_0()
                                        .text_xs()
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_ellipsis(),
                                )
                                .child(
                                    div()
                                        .w(px(24.0))
                                        .flex_shrink_0()
                                        .flex()
                                        .justify_end()
                                        .child(
                                            Button::new(SharedString::from(format!(
                                                "v1-git-stage-{}-{ix}",
                                                if section_staged { "staged" } else { "changes" }
                                            )))
                                            .ghost()
                                            .xsmall()
                                            .icon(Icon::new(if section_staged {
                                                gpui_kit::assets::IconName::Undo2
                                            } else {
                                                gpui_kit::assets::IconName::Plus
                                            }))
                                            .tooltip(if section_staged {
                                                tr("取消暂存文件")
                                            } else {
                                                tr("暂存文件")
                                            })
                                            .on_click(move |_, window, cx| {
                                                cx.stop_propagation();
                                                let Some(weak) = action_weak.upgrade() else {
                                                    return;
                                                };
                                                let ws = action_ws.clone();
                                                let path = action_path.clone();
                                                let orig_path = action_orig_path.clone();
                                                window.defer(cx, move |window, cx| {
                                                    weak.update(cx, |this, cx| {
                                                        this.toggle_git_file(
                                                            &ws,
                                                            &path,
                                                            orig_path.as_deref(),
                                                            section_staged,
                                                            window,
                                                            cx,
                                                        );
                                                    });
                                                });
                                            }),
                                        ),
                                ),
                        )
                        .on_click(move |_, window, cx| {
                            let Some(weak) = weak.upgrade() else {
                                return;
                            };
                            let ws_id = ws_id.clone();
                            let path = path.clone();
                            let orig_path = orig_path.clone();
                            window.defer(cx, move |window, cx| {
                                weak.update(cx, |this, cx| {
                                    this.open_diff(
                                        &ws_id,
                                        &path,
                                        orig_path.as_deref(),
                                        section_staged,
                                        window,
                                        cx,
                                    );
                                });
                            });
                        })
                    })
                    .collect::<Vec<_>>()
            };

        let section = |title: SharedString,
                       count: usize,
                       section_staged: bool,
                       collapsed: bool,
                       rows: Vec<ListItem>,
                       cx: &mut Context<Self>| {
            let section = v_flex().gap_0p5().child(
                h_flex()
                    .id(("v1-git-section-header", section_staged as usize))
                    .px_3()
                    .py_1()
                    .gap_2()
                    .items_center()
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if section_staged {
                            this.git_staged_collapsed = !this.git_staged_collapsed;
                        } else {
                            this.git_changes_collapsed = !this.git_changes_collapsed;
                        }
                        cx.notify();
                    }))
                    .child(
                        Label::new(if collapsed { "▸" } else { "▾" })
                            .id(("v1-git-section-chevron", section_staged as usize))
                            .text_xs()
                            .text_color(muted),
                    )
                    .child(
                        Label::new(title)
                            .id(("v1-git-section-title", section_staged as usize))
                            .text_xs()
                            .font_bold()
                            .text_color(muted),
                    )
                    .child(
                        Label::new(count.to_string())
                            .id(("v1-git-section-count", section_staged as usize))
                            .text_xs()
                            .text_color(muted),
                    ),
            );
            if collapsed {
                section
            } else {
                section.children(rows)
            }
        };

        let has_files = !data.files.is_empty();

        v_flex()
            .size_full()
            .child(
                h_flex()
                    .px_3()
                    .py_2()
                    .gap_2()
                    .items_center()
                    .child(
                        Icon::new(gpui_kit::assets::IconName::GitBranch)
                            .xsmall()
                            .text_color(muted),
                    )
                    .child(Label::new(branch).text_xs().font_semibold())
                    .children((ahead > 0).then(|| {
                        Label::new(format!("↑{ahead}"))
                            .text_xs()
                            .text_color(success)
                    }))
                    .children((behind > 0).then(|| {
                        Label::new(format!("↓{behind}"))
                            .text_xs()
                            .text_color(warning)
                    }))
                    .child(div().flex_1())
                    .child(
                        Label::new(tr_args(
                            "更改 ({count})",
                            &[("count", data.files.len().to_string())],
                        ))
                        .text_xs()
                        .text_color(muted),
                    ),
            )
            .children(data.error.as_ref().map(|error| {
                div()
                    .px_3()
                    .py_2()
                    .text_xs()
                    .text_color(danger)
                    .child(error.clone())
            }))
            .children((!data.repo).then(|| {
                div()
                    .px_3()
                    .py_2()
                    .text_xs()
                    .text_color(muted)
                    .child(tr("当前工作区不是 Git 仓库"))
            }))
            .child(
                v_flex()
                    .px_3()
                    .pb_2()
                    .gap_1()
                    .child(Input::new(&message))
                    .children(
                        data.message_error
                            .as_ref()
                            .map(|error| Label::new(error.clone()).text_xs().text_color(danger)),
                    )
                    .child(
                        h_flex()
                            .w_full()
                            .gap_2()
                            .items_center()
                            .child(div().flex_1().min_w_0().child({
                                let button_weak = weak.clone();
                                let menu_weak = weak.clone();
                                DropdownButton::new("v1-git-commit-actions")
                                    .w_full()
                                    .button(
                                        Button::new("v1-git-commit")
                                            .flex_1()
                                            .min_w_0()
                                            .label(tr("提交"))
                                            .disabled(committing)
                                            .on_click(move |_, window, cx| {
                                                let weak = button_weak.clone();
                                                window.defer(cx, move |window, cx| {
                                                    let _ = weak.update(cx, |this, cx| {
                                                        this.commit_git(false, window, cx);
                                                    });
                                                });
                                            }),
                                    )
                                    .primary()
                                    .small()
                                    .disabled(committing)
                                    .menu_accessibility_label(tr("更多提交选项"))
                                    .dropdown_menu(move |menu, _, _| {
                                        let commit_weak = menu_weak.clone();
                                        let push_weak = menu_weak.clone();
                                        menu.item(
                                            PopupMenuItem::new(tr("提交"))
                                                .disabled(committing)
                                                .on_click(move |_, window, cx| {
                                                    let weak = commit_weak.clone();
                                                    window.defer(cx, move |window, cx| {
                                                        let _ = weak.update(cx, |this, cx| {
                                                            this.commit_git(false, window, cx);
                                                        });
                                                    });
                                                }),
                                        )
                                        .item(
                                            PopupMenuItem::new(tr("提交并推送"))
                                                .disabled(committing)
                                                .on_click(move |_, window, cx| {
                                                    let weak = push_weak.clone();
                                                    window.defer(cx, move |window, cx| {
                                                        let _ = weak.update(cx, |this, cx| {
                                                            this.commit_git(true, window, cx);
                                                        });
                                                    });
                                                }),
                                        )
                                    })
                            }))
                            .children(
                                committing
                                    .then(|| Label::new(tr("提交中…")).text_xs().text_color(muted)),
                            ),
                    ),
            )
            .child(
                v_flex()
                    .id("v1-git-rows")
                    .flex_1()
                    .min_h_0()
                    .gap_1()
                    .overflow_y_scroll()
                    .children((!staged.is_empty()).then(|| {
                        section(
                            tr("已暂存").into(),
                            staged.len(),
                            true,
                            self.git_staged_collapsed,
                            rows(&staged, true),
                            cx,
                        )
                    }))
                    .children((!changes.is_empty()).then(|| {
                        section(
                            tr("更改").into(),
                            changes.len(),
                            false,
                            self.git_changes_collapsed,
                            rows(&changes, false),
                            cx,
                        )
                    }))
                    .children((data.repo && !has_files && data.error.is_none()).then(|| {
                        Empty::new().header(
                            EmptyHeader::new()
                                .title(EmptyTitle::new().child(tr("工作区没有更改")))
                                .description(
                                    EmptyDescription::new()
                                        .child(tr("工作区和暂存区都没有待处理的文件")),
                                ),
                        )
                    })),
            )
            .child(
                h_flex()
                    .id("v1-git-graph-header")
                    .px_3()
                    .py_1()
                    .gap_2()
                    .items_center()
                    .border_t_1()
                    .border_color(border)
                    .cursor_pointer()
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.git_graph_open = !this.git_graph_open;
                        cx.notify();
                    }))
                    .child(
                        Label::new(if graph_open { "▾" } else { "▸" })
                            .id("v1-git-graph-chevron")
                            .text_xs()
                            .text_color(muted),
                    )
                    .child(
                        Label::new(tr("提交图"))
                            .id("v1-git-graph-title")
                            .text_xs()
                            .font_semibold(),
                    )
                    .child(div().flex_1())
                    .child(
                        Label::new(commit_count.to_string())
                            .id("v1-git-graph-count")
                            .text_xs()
                            .text_color(muted),
                    ),
            )
            .children(graph_open.then_some(commit_list).flatten().map(|list| {
                div()
                    .h(px(GIT_GRAPH_HEIGHT))
                    .flex_shrink_0()
                    .child(List::new(list).size_full())
            }))
            .child(
                h_flex()
                    .px_3()
                    .py_2()
                    .gap_2()
                    .border_t_1()
                    .border_color(border)
                    .child(
                        Button::new("v1-stage-all")
                            .primary()
                            .small()
                            .icon(gpui_kit::assets::IconName::GitBranch)
                            .label(tr("暂存全部"))
                            .disabled(!has_files)
                            .on_click({
                                let weak = weak.clone();
                                move |_, window, cx| {
                                    let weak = weak.clone();
                                    window.defer(cx, move |_, cx| {
                                        let _ = weak.update(cx, |this, cx| this.stage_all(cx));
                                    });
                                }
                            }),
                    )
                    .child(
                        Button::new("v1-unstage-all")
                            .secondary()
                            .small()
                            .icon(gpui_kit::assets::IconName::Undo2)
                            .label(tr("取消暂存全部"))
                            .disabled(staged.is_empty())
                            .on_click({
                                let weak = weak.clone();
                                move |_, window, cx| {
                                    let weak = weak.clone();
                                    window.defer(cx, move |_, cx| {
                                        let _ = weak.update(cx, |this, cx| this.unstage_all(cx));
                                    });
                                }
                            }),
                    )
                    .child(div().flex_1()),
            )
            .into_any_element()
    }
}

impl EventEmitter<PanelEvent> for ToolPanel {}

impl BasePanel for ToolPanel {
    fn panel_name(&self) -> &'static str {
        self.kind.panel_name()
    }

    fn closable(&self, _: &App) -> bool {
        false
    }

    fn zoomable(&self, _: &App) -> bool {
        false
    }
}

impl Panel for ToolPanel {
    fn title(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let active = cx.theme().foreground;
        let muted = cx.theme().muted_foreground;
        h_flex()
            .gap_2()
            .items_center()
            .text_color(active)
            .child(Icon::new(self.kind.icon()).xsmall().text_color(muted))
            .child(Label::new(self.kind.title()).text_xs().font_semibold())
    }

    fn inner_padding(&self, _: &App) -> bool {
        false
    }

    fn title_bar(&self, _: &App) -> bool {
        true
    }
}

impl Focusable for ToolPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for ToolPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        match self.kind {
            ToolKind::Files => self.files_panel(cx),
            ToolKind::Search => self.search_panel(cx),
            ToolKind::Git => self.git_panel(cx),
        }
    }
}

fn has_code_extension(name: &str) -> bool {
    matches!(
        name.rsplit_once('.').map(|(_, extension)| extension),
        Some(
            "rs" | "toml"
                | "json"
                | "md"
                | "ts"
                | "tsx"
                | "js"
                | "jsx"
                | "css"
                | "html"
                | "py"
                | "go"
                | "c"
                | "h"
                | "cpp"
                | "hpp"
                | "sh"
                | "ps1"
        )
    )
}
