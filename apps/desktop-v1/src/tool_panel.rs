//! gpui-kit DockArea panels backed by snapshots of the active workspace.
//!
//! A panel never updates `DeckApp` while rendering. It reads its own snapshot
//! and reaches the shell through a weak handle only from input handlers, which
//! keeps DockArea's child rendering outside the root entity's active update.

use std::collections::HashSet;

use cob_fs::FindHit;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, Sizable as _, StyledExt as _,
    button::{Button, ButtonVariants as _},
    dock::{BasePanel, Panel, PanelEvent},
    h_flex,
    input::{Input, InputState},
    label::Label,
    list::ListItem,
    tree::{Tree, TreeEntry, TreeState},
    v_flex,
};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, Context, Entity, EventEmitter, FocusHandle, Focusable, Render, SharedString,
    WeakEntity, Window, div, px,
};

use crate::app::{DeckApp, ToolKind};

#[derive(Clone)]
pub(crate) struct FilesToolData {
    pub ws_id: String,
    pub tree: Entity<TreeState>,
    pub dirs: HashSet<String>,
}

#[derive(Clone)]
pub(crate) struct SearchToolData {
    pub ws_id: String,
    pub input: Entity<InputState>,
    pub hits: Vec<FindHit>,
}

#[derive(Clone)]
pub(crate) struct GitToolFile {
    pub path: String,
    pub name: String,
    pub folder: String,
    pub code: char,
}

#[derive(Clone)]
pub(crate) struct GitToolData {
    pub ws_id: String,
    pub repo: bool,
    pub branch: SharedString,
    pub ahead: u32,
    pub behind: u32,
    pub files: Vec<GitToolFile>,
    pub error: Option<SharedString>,
}

pub struct ToolPanel {
    owner: WeakEntity<DeckApp>,
    kind: ToolKind,
    focus_handle: FocusHandle,
    files: Option<FilesToolData>,
    search: Option<SearchToolData>,
    git: Option<GitToolData>,
}

impl ToolPanel {
    pub fn new(owner: WeakEntity<DeckApp>, kind: ToolKind, cx: &mut Context<Self>) -> Self {
        Self {
            owner,
            kind,
            focus_handle: cx.focus_handle(),
            files: None,
            search: None,
            git: None,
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
        self.git = Some(data);
        cx.notify();
    }

    fn files_panel(&self, _cx: &mut Context<Self>) -> AnyElement {
        let Some(data) = &self.files else {
            return div().size_full().into_any_element();
        };
        let weak = self.owner.clone();
        let dirs = data.dirs.clone();
        let ws_id = data.ws_id.clone();
        let tree = data.tree.clone();
        div()
            .size_full()
            .py_2()
            .child(Tree::new(
                &tree,
                move |_ix, entry: &TreeEntry, selected, _window, cx| {
                    let path = entry.item().id.to_string();
                    let is_dir = dirs.contains(&path);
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
                    let weak = weak.clone();
                    let ws_id = ws_id.clone();
                    let path_for_click = path.clone();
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
            ))
            .into_any_element()
    }

    fn search_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(data) = &self.search else {
            return div().size_full().into_any_element();
        };
        let muted = cx.theme().muted_foreground;
        let accent = cx.theme().accent;
        let weak = self.owner.clone();
        let ws_id = data.ws_id.clone();
        let hits = data.hits.clone();
        let input = data.input.clone();

        v_flex()
            .size_full()
            .p_3()
            .gap_3()
            .child(
                v_flex().gap_2().child(Input::new(&input)).child(
                    Label::new(format!("{} 个匹配（按文件名）", hits.len()))
                        .text_xs()
                        .text_color(muted),
                ),
            )
            .child(
                v_flex()
                    .id("v1-search-hits")
                    .flex_1()
                    .min_h_0()
                    .gap_1()
                    .overflow_y_scroll()
                    .children(hits.into_iter().enumerate().map(|(ix, hit)| {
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
                    })),
            )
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

        let rows = data.files.iter().enumerate().map(|(ix, file)| {
            let color = match file.code {
                'A' | '?' => success,
                'D' => danger,
                _ => warning,
            };
            let weak = weak.clone();
            let ws_id = ws_id.clone();
            let path = file.path.clone();
            ListItem::new(("v1-git-row", ix))
                .h(px(30.0))
                .px_3()
                .child(
                    h_flex()
                        .w_full()
                        .gap_2()
                        .items_center()
                        .child(
                            Label::new(file.code.to_string())
                                .text_xs()
                                .text_color(color),
                        )
                        .child(
                            Icon::new(gpui_kit::assets::IconName::FileText)
                                .xsmall()
                                .text_color(muted),
                        )
                        .child(Label::new(file.name.clone()).text_xs())
                        .child(div().flex_1())
                        .child(Label::new(file.folder.clone()).text_xs().text_color(muted)),
                )
                .on_click(move |_, window, cx| {
                    let Some(weak) = weak.upgrade() else {
                        return;
                    };
                    let ws_id = ws_id.clone();
                    let path = path.clone();
                    window.defer(cx, move |window, cx| {
                        weak.update(cx, |this, cx| {
                            this.open_file(&ws_id, &path, window, cx);
                        });
                    });
                })
        });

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
                        Label::new(format!("更改 ({})", data.files.len()))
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
                    .child("当前工作区不是 Git 仓库")
            }))
            .child(
                div()
                    .id("v1-git-rows")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .children(rows.collect::<Vec<_>>()),
            )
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
                            .label("暂存全部")
                            .disabled(data.files.is_empty())
                            .on_click(move |_, window, cx| {
                                let weak = weak.clone();
                                window.defer(cx, move |_, cx| {
                                    let _ = weak.update(cx, |this, cx| this.stage_all(cx));
                                });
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
