#![cfg_attr(windows, windows_subsystem = "windows")]

//! 1.0 UI demo: the CobDeck workbench assembled from gpui-kit components.
//!
//! This is a visual prototype for KIT-5 (docs/GPUI-KIT.md). The data layers
//! (sessions, files, Git, agents) are mocked on purpose: the point is to see
//! what a full gpui-kit build of the workbench looks like and how the stock
//! components behave together.

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, Icon, IndexPath, Sizable as _, StyledExt as _, Theme, ThemeMode, TitleBar,
    WindowExt as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputEvent, InputState},
    label::Label,
    list::{List, ListDelegate, ListItem, ListState},
    menu::PopupMenuItem,
    notification::Notification,
    setting::{NumberFieldOptions, SettingField, SettingGroup, SettingItem, SettingPage, Settings},
    sidebar::{
        Sidebar, SidebarCollapsible, SidebarFooter, SidebarGroup, SidebarHeader, SidebarMenu,
        SidebarMenuItem, SidebarToggleButton,
    },
    status_bar::StatusBar,
    tab::{Tab, TabBar},
    tree::{Tree, TreeEntry, TreeItem, TreeState},
    v_flex,
};
use gpui_kit::prelude::*;
use gpui_kit::*;

// ---------------------------------------------------------------------------
// Mock data
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum Agent {
    Working,
    Waiting,
    Idle,
}

#[derive(Clone, Copy)]
struct WorkspaceItem {
    name: &'static str,
    branch: &'static str,
    agent: Agent,
    remote: bool,
}

const WORKSPACES: &[WorkspaceItem] = &[
    WorkspaceItem {
        name: "cob-deck",
        branch: "feat/1.0-gpui-kit",
        agent: Agent::Working,
        remote: false,
    },
    WorkspaceItem {
        name: "ely-terminal",
        branch: "main",
        agent: Agent::Waiting,
        remote: false,
    },
    WorkspaceItem {
        name: "docs-site",
        branch: "main",
        agent: Agent::Idle,
        remote: false,
    },
    WorkspaceItem {
        name: "api-gateway",
        branch: "release/2.4",
        agent: Agent::Idle,
        remote: true,
    },
    WorkspaceItem {
        name: "edge-worker",
        branch: "main",
        agent: Agent::Working,
        remote: true,
    },
];

const LOCAL_COUNT: usize = 3;

#[derive(Clone, Copy, PartialEq, Eq)]
enum DockTab {
    Files,
    Search,
    Git,
}

const TERM_DEFAULT: u32 = 0xc9d1d9;
const TERM_MUTED: u32 = 0x8b949e;
const TERM_GREEN: u32 = 0x7ee787;
const TERM_BLUE: u32 = 0x79c0ff;
const TERM_PURPLE: u32 = 0xd2a8ff;
const TERM_YELLOW: u32 = 0xe3b341;

type TermSeg = (&'static str, u32);

const TERM_LINES: &[&[TermSeg]] = &[
    &[
        ("❯ ", TERM_GREEN),
        ("cargo run -p cobdeck-kit-demo", TERM_DEFAULT),
    ],
    &[
        ("   Compiling ", TERM_MUTED),
        (
            concat!("cobdeck-kit-demo v", env!("CARGO_PKG_VERSION")),
            TERM_DEFAULT,
        ),
    ],
    &[
        ("    Finished ", TERM_BLUE),
        (
            "dev profile [unoptimized + debuginfo] target(s) in 0.42s",
            TERM_MUTED,
        ),
    ],
    &[
        ("     Running ", TERM_BLUE),
        ("`target\\debug\\cobdeck-kit-demo.exe`", TERM_DEFAULT),
    ],
    &[],
    &[
        ("● ", TERM_PURPLE),
        ("Claude Code", TERM_DEFAULT),
        ("   工作中 · 03:12", TERM_MUTED),
    ],
    &[
        ("│ ", TERM_MUTED),
        ("正在把工作台主界面迁移到 gpui-kit 组件", TERM_DEFAULT),
    ],
    &[
        ("│ ", TERM_MUTED),
        (
            "Sidebar / TabBar / Tree / Command 逐个核对 API",
            TERM_DEFAULT,
        ),
    ],
    &[
        ("✻ ", TERM_YELLOW),
        ("Working", TERM_DEFAULT),
        (" … (esc to interrupt)", TERM_MUTED),
    ],
    &[],
    &[("❯ ", TERM_GREEN), ("▌", TERM_DEFAULT)],
];

#[derive(Clone, Copy)]
struct GitRow {
    status: char,
    name: &'static str,
    folder: &'static str,
}

const GIT_ROWS: &[GitRow] = &[
    GitRow {
        status: 'M',
        name: "apps/kit-demo/src/main.rs",
        folder: "gpui-kit demo",
    },
    GitRow {
        status: 'A',
        name: "apps/kit-demo/Cargo.toml",
        folder: "gpui-kit demo",
    },
    GitRow {
        status: 'M',
        name: "Cargo.toml",
        folder: "workspace",
    },
    GitRow {
        status: 'D',
        name: "docs/old-notes.md",
        folder: "docs",
    },
];

const SEARCH_HITS: &[(&str, &str, &str)] = &[
    (
        "crates/cob-term-core/src/terminal.rs",
        "pub struct Terminal",
        "pub struct Terminal {",
    ),
    (
        "crates/cob-term-core/src/ghostty/mod.rs",
        "Terminal",
        "impl Terminal {",
    ),
    (
        "apps/desktop/src/ui/terminal.rs",
        "TerminalView",
        "impl TerminalView {",
    ),
    (
        "apps/desktop/src/app/panes.rs",
        "keyboard_owner",
        "fn keyboard_owner(&self) {",
    ),
];

const TAB_TITLES: &[(&str, IconName)] = &[
    ("zsh — cob-deck", IconName::SquareTerminal),
    ("Claude Code", IconName::Bot),
    ("cargo test", IconName::FlaskConical),
    ("日志", IconName::ScrollText),
];

const COMMANDS: &[(&str, &str)] = &[
    ("新建标签页", "Ctrl+Shift+T"),
    ("打开设置", "Ctrl+,"),
    ("切换深色 / 浅色主题", "Ctrl+Shift+L"),
    ("显示 / 隐藏文件面板", "Ctrl+B"),
    ("新建 SSH 连接…", ""),
];

// ---------------------------------------------------------------------------
// Demo preferences (global state behind the Settings page)
// ---------------------------------------------------------------------------

struct DemoPrefs {
    theme: SharedString,
    font_size: f64,
    auto_save: bool,
    blur: bool,
}

impl Global for DemoPrefs {}

impl Default for DemoPrefs {
    fn default() -> Self {
        Self {
            theme: "深色".into(),
            font_size: 16.0,
            auto_save: true,
            blur: true,
        }
    }
}

fn apply_theme_name(name: &str, cx: &mut App) {
    let mode = if name == "浅色" {
        ThemeMode::Light
    } else {
        ThemeMode::Dark
    };
    let size = cx.global::<DemoPrefs>().font_size as f32;
    Theme::change(mode, None, cx);
    Theme::update(cx, |theme| {
        theme.font_size = px(size);
    });
    cx.refresh_windows();
}

fn toggle_theme_global(cx: &mut App) {
    let next = if cx.theme().is_dark() {
        ThemeMode::Light
    } else {
        ThemeMode::Dark
    };
    let name: SharedString = match next {
        ThemeMode::Light => "浅色".into(),
        ThemeMode::Dark => "深色".into(),
    };
    Theme::change(next, None, cx);
    cx.global_mut::<DemoPrefs>().theme = name;
    cx.refresh_windows();
}

// ---------------------------------------------------------------------------
// Git list delegate (virtualized `List` from gpui-kit)
// ---------------------------------------------------------------------------

struct GitList {
    selected: Option<IndexPath>,
}

impl ListDelegate for GitList {
    type Item = ListItem;

    fn items_count(&self, _section: usize, _cx: &App) -> usize {
        GIT_ROWS.len()
    }

    fn render_item(
        &mut self,
        ix: IndexPath,
        _window: &mut Window,
        cx: &mut Context<ListState<Self>>,
    ) -> Option<ListItem> {
        let row = GIT_ROWS.get(ix.row)?;
        let color = match row.status {
            'A' => cx.theme().success,
            'D' => cx.theme().danger,
            _ => cx.theme().warning,
        };
        let muted = cx.theme().muted_foreground;
        Some(
            ListItem::new(ix).h(px(32.0)).px_3().child(
                h_flex()
                    .w_full()
                    .gap_2()
                    .items_center()
                    .child(
                        Label::new(row.status.to_string())
                            .text_xs()
                            .text_color(color),
                    )
                    .child(Icon::new(IconName::FileText).xsmall().text_color(muted))
                    .child(Label::new(row.name).text_xs())
                    .child(div().flex_1())
                    .child(Label::new(row.folder).text_xs().text_color(muted)),
            ),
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
}

// ---------------------------------------------------------------------------
// App
// ---------------------------------------------------------------------------

struct KitDemo {
    rail: bool,
    active_ws: usize,
    active_tab: usize,
    dock_tab: DockTab,
    search: Entity<InputState>,
    files: Entity<TreeState>,
    git: Entity<ListState<GitList>>,
    settings_open: bool,
    palette_open: bool,
    palette_input: Option<Entity<InputState>>,
}

impl KitDemo {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("搜索文件内容…"));
        cx.subscribe_in(
            &search,
            window,
            |_this, _input, event: &InputEvent, _window, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            },
        )
        .detach();

        let files = cx.new(|cx| TreeState::new(cx).items([mock_file_tree()]));
        let git = cx.new(|cx| ListState::new(GitList { selected: None }, window, cx));

        Self {
            rail: false,
            active_ws: 0,
            active_tab: 0,
            dock_tab: DockTab::Files,
            search,
            files,
            git,
            settings_open: false,
            palette_open: false,
            palette_input: None,
        }
    }

    fn toast(&self, window: &mut Window, cx: &mut App, message: impl Into<SharedString>) {
        window.push_notification(Notification::success(message), cx);
    }

    fn open_settings(&mut self, cx: &mut Context<Self>) {
        self.settings_open = true;
        cx.notify();
    }

    fn open_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.palette_input =
            Some(cx.new(|cx| InputState::new(window, cx).placeholder("输入命令或搜索…")));
        self.palette_open = true;
        cx.notify();
    }

    fn close_overlays(&mut self, cx: &mut Context<Self>) {
        self.settings_open = false;
        self.palette_open = false;
        self.palette_input = None;
        cx.notify();
    }

    fn toggle_theme(&mut self, cx: &mut App) {
        toggle_theme_global(cx);
    }

    fn agent_color(&self, agent: Agent, cx: &App) -> Hsla {
        let theme = cx.theme();
        match agent {
            Agent::Working => theme.success,
            Agent::Waiting => theme.warning,
            Agent::Idle => theme.muted_foreground,
        }
    }

    fn overlay_layer(&self, settings: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let card = if settings {
            self.settings_card(cx).into_any_element()
        } else {
            self.palette_card(cx).into_any_element()
        };
        div()
            .absolute()
            .inset_0()
            .child(
                div()
                    .id("overlay-backdrop")
                    .absolute()
                    .inset_0()
                    .bg(rgba(0x00000073))
                    .occlude()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| this.close_overlays(cx)),
                    ),
            )
            .child(
                v_flex()
                    .absolute()
                    .inset_0()
                    .items_center()
                    .justify_center()
                    .child(card),
            )
    }

    fn settings_card(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let bg = cx.theme().background;
        let border = cx.theme().border;
        v_flex()
            .id("settings-card")
            .occlude()
            .w(px(900.0))
            .h(px(600.0))
            .bg(bg)
            .border_1()
            .border_color(border)
            .rounded_lg()
            .p_4()
            .gap_3()
            .child(
                h_flex()
                    .items_center()
                    .gap_2()
                    .child(Label::new("设置").text_lg().font_semibold())
                    .child(div().flex_1())
                    .child(
                        Button::new("settings-close")
                            .ghost()
                            .xsmall()
                            .icon(IconName::Close)
                            .on_click(cx.listener(|this, _, _, cx| this.close_overlays(cx))),
                    ),
            )
            .child(div().flex_1().min_h_0().child(settings_view()))
    }

    fn palette_card(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let bg = cx.theme().background;
        let border = cx.theme().border;
        let accent = cx.theme().accent;
        let muted = cx.theme().muted_foreground;
        let input = self
            .palette_input
            .clone()
            .expect("palette input is created when the palette opens");
        let weak = cx.entity().downgrade();

        let rows = COMMANDS.iter().enumerate().map(|(ix, (label, hint))| {
            let weak = weak.clone();
            h_flex()
                .id(("cmd", ix))
                .w_full()
                .px_2()
                .py_1p5()
                .gap_2()
                .items_center()
                .rounded_md()
                .hover(move |this| this.bg(accent))
                .cursor_pointer()
                .child(Icon::new(IconName::ChevronRight).xsmall().text_color(muted))
                .child(Label::new(*label).text_sm())
                .child(div().flex_1())
                .child(Label::new(*hint).text_xs().text_color(muted))
                .on_click(move |_, _, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        match *label {
                            "打开设置" => this.settings_open = true,
                            "显示 / 隐藏文件面板" => this.dock_tab = DockTab::Files,
                            "切换深色 / 浅色主题" => toggle_theme_global(cx),
                            _ => {}
                        }
                        this.palette_open = false;
                        cx.notify();
                    });
                })
        });

        v_flex()
            .id("palette-card")
            .occlude()
            .w(px(560.0))
            .bg(bg)
            .border_1()
            .border_color(border)
            .rounded_lg()
            .p_4()
            .gap_3()
            .child(
                h_flex()
                    .items_center()
                    .gap_2()
                    .child(Label::new("命令面板").text_lg().font_semibold())
                    .child(div().flex_1())
                    .child(
                        Button::new("palette-close")
                            .ghost()
                            .xsmall()
                            .icon(IconName::Close)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.palette_open = false;
                                cx.notify();
                            })),
                    ),
            )
            .child(Input::new(&input))
            .child(v_flex().gap_0p5().children(rows))
            .child(
                Label::new("Enter 执行 · Esc 关闭")
                    .text_xs()
                    .text_color(muted),
            )
    }
}

fn settings_view() -> Settings {
    let theme_options = vec![
        (SharedString::from("深色"), SharedString::from("深色")),
        (SharedString::from("浅色"), SharedString::from("浅色")),
    ];
    Settings::new("kit-demo-settings")
        .page(
            SettingPage::new("外观")
                .icon(IconName::Settings)
                .description("界面主题与字体")
                .default_open(true)
                .group(
                    SettingGroup::new().title("主题").items([
                        SettingItem::new(
                            "配色模式",
                            SettingField::dropdown(
                                theme_options,
                                |cx| cx.global::<DemoPrefs>().theme.clone(),
                                |name, cx| {
                                    apply_theme_name(name.as_ref(), cx);
                                    cx.global_mut::<DemoPrefs>().theme = name;
                                },
                            ),
                        )
                        .description("跟随 gpui-kit 的明暗主题"),
                        SettingItem::new(
                            "界面字号",
                            SettingField::number_input(
                                NumberFieldOptions {
                                    min: 11.0,
                                    max: 22.0,
                                    step: 1.0,
                                },
                                |cx| cx.global::<DemoPrefs>().font_size,
                                |value, cx| {
                                    cx.global_mut::<DemoPrefs>().font_size = value;
                                    Theme::update(cx, |theme| {
                                        theme.font_size = px(value as f32);
                                    });
                                },
                            ),
                        )
                        .description("16 为设计基准，界面按 rem 缩放"),
                    ]),
                )
                .group(
                    SettingGroup::new().title("窗口").items([
                        SettingItem::new(
                            "毛玻璃窗口",
                            SettingField::switch(
                                |cx| cx.global::<DemoPrefs>().blur,
                                |value, cx| {
                                    cx.global_mut::<DemoPrefs>().blur = value;
                                    cx.refresh_windows();
                                },
                            ),
                        )
                        .description("CobDeck 的 frosted 材质（demo 中为占位）"),
                        SettingItem::new(
                            "自动保存",
                            SettingField::switch(
                                |cx| cx.global::<DemoPrefs>().auto_save,
                                |value, cx| {
                                    cx.global_mut::<DemoPrefs>().auto_save = value;
                                },
                            ),
                        )
                        .description("编辑后 800ms 写入磁盘"),
                    ]),
                ),
        )
        .page(
            SettingPage::new("终端").icon(IconName::Terminal).group(
                SettingGroup::new().title("行为").items([
                    SettingItem::new("复制即选中", SettingField::switch(|_| true, |_, _| {}))
                        .description("选中文本后自动复制"),
                    SettingItem::new(
                        "光标形状",
                        SettingField::dropdown(
                            vec![
                                (SharedString::from("块"), SharedString::from("块")),
                                (SharedString::from("竖线"), SharedString::from("竖线")),
                                (SharedString::from("下划线"), SharedString::from("下划线")),
                            ],
                            |_| SharedString::from("块"),
                            |_, _| {},
                        ),
                    ),
                ]),
            ),
        )
}

impl Render for KitDemo {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let bg = cx.theme().background;
        let fg = cx.theme().foreground;
        let border = cx.theme().border;
        let dark = cx.theme().is_dark();

        let mut root = v_flex()
            .size_full()
            .bg(bg)
            .text_color(fg)
            .child(self.title_bar(dark, cx))
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .child(self.sidebar(cx))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .child(self.tab_bar(cx))
                            .child(self.terminal(cx))
                            .child(self.terminal_status(cx)),
                    )
                    .child(self.dock(border, cx)),
            )
            .child(self.status_bar(cx));

        if self.settings_open {
            root = root.child(self.overlay_layer(true, cx));
        }
        if self.palette_open {
            root = root.child(self.overlay_layer(false, cx));
        }
        root
    }
}

// ---------------------------------------------------------------------------
// Chrome
// ---------------------------------------------------------------------------

impl KitDemo {
    fn title_bar(&mut self, _dark: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let primary = cx.theme().primary;

        TitleBar::new().child(
            h_flex()
                .flex_1()
                .gap_2()
                .items_center()
                .child(Icon::new(IconName::SquareTerminal).text_color(primary))
                .child(Label::new("CobDeck").text_sm().font_semibold())
                .child(
                    Label::new(concat!(env!("CARGO_PKG_VERSION"), " · gpui-kit demo"))
                        .text_xs()
                        .text_color(muted),
                )
                .child(div().flex_1()),
        )
    }

    fn sidebar(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let local_rows: Vec<SidebarMenuItem> = WORKSPACES
            .iter()
            .take(LOCAL_COUNT)
            .enumerate()
            .map(|(ix, ws)| self.workspace_item(ix, ws, cx))
            .collect();
        let remote_rows: Vec<SidebarMenuItem> = WORKSPACES
            .iter()
            .enumerate()
            .skip(LOCAL_COUNT)
            .map(|(ix, ws)| self.workspace_item(ix, ws, cx))
            .collect();

        let muted = cx.theme().muted_foreground;

        Sidebar::<SidebarGroup<SidebarMenu>>::new("workspaces")
            .collapsible(SidebarCollapsible::Icon)
            .collapsed(self.rail)
            .header(
                SidebarHeader::new().child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .child(Label::new("工作区").text_xs().text_color(muted))
                        .child(
                            Button::new("new-workspace")
                                .ghost()
                                .xsmall()
                                .icon(IconName::Plus)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.toast(window, cx, "新建工作区（demo）");
                                })),
                        ),
                ),
            )
            .child(
                SidebarGroup::<SidebarMenu>::new("本机")
                    .child(SidebarMenu::new().children(local_rows)),
            )
            .child(
                SidebarGroup::<SidebarMenu>::new("远程主机")
                    .suffix(|_, _| Icon::new(IconName::Server))
                    .child(SidebarMenu::new().children(remote_rows)),
            )
            .footer(
                SidebarFooter::new().child(
                    Button::new("settings-footer")
                        .ghost()
                        .small()
                        .icon(IconName::Settings)
                        .label("设置")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.open_settings(cx);
                        })),
                ),
            )
    }

    fn workspace_item(
        &self,
        ix: usize,
        ws: &WorkspaceItem,
        cx: &mut Context<Self>,
    ) -> SidebarMenuItem {
        let dot = self.agent_color(ws.agent, cx);
        let icon = if ws.remote {
            IconName::Server
        } else {
            IconName::Folder
        };
        SidebarMenuItem::new(ws.name)
            .icon(icon)
            .active(ix == self.active_ws)
            .suffix(move |_, _| div().size(px(6.0)).rounded_full().bg(dot))
            .context_menu(|menu, _, _| {
                menu.item(PopupMenuItem::new("在新窗口打开"))
                    .item(PopupMenuItem::new("复制路径"))
                    .separator()
                    .item(PopupMenuItem::new("关闭工作区"))
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                this.active_ws = ix;
                cx.notify();
            }))
    }

    fn tab_bar(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let bg = cx.theme().tab_bar;
        let border = cx.theme().border;
        let muted = cx.theme().muted_foreground;
        let dark = cx.theme().is_dark();

        let tabs = TAB_TITLES.iter().enumerate().map(|(ix, (title, icon))| {
            let icon = *icon;
            Tab::new()
                .label(*title)
                .prefix(Icon::new(icon).xsmall())
                .suffix(
                    Button::new(("close-tab", ix))
                        .ghost()
                        .xsmall()
                        .icon(IconName::Close)
                        .text_color(muted),
                )
        });

        div()
            .flex_shrink_0()
            .bg(bg)
            .border_b_1()
            .border_color(border)
            .child(
                TabBar::new("main-tabs")
                    .folder()
                    .selected_index(self.active_tab)
                    .on_click(cx.listener(|this, ix: &usize, _, cx| {
                        this.active_tab = *ix;
                        cx.notify();
                    }))
                    .children(tabs)
                    .suffix(
                        h_flex()
                            .px_2()
                            .gap_1()
                            .child(
                                Button::new("new-tab")
                                    .ghost()
                                    .xsmall()
                                    .icon(IconName::Plus)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.toast(window, cx, "新建标签页（demo）");
                                    })),
                            )
                            .child(
                                Button::new("split-right")
                                    .ghost()
                                    .xsmall()
                                    .icon(IconName::PanelLeft)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.toast(window, cx, "右侧分屏（demo）");
                                    })),
                            )
                            .child(div().w(px(1.0)).h(px(18.0)).bg(border))
                            .child(
                                Button::new("palette")
                                    .ghost()
                                    .xsmall()
                                    .icon(IconName::Command)
                                    .tooltip("Ctrl+Shift+P")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.open_palette(window, cx);
                                    })),
                            )
                            .child(
                                Button::new("theme")
                                    .ghost()
                                    .xsmall()
                                    .icon(if dark { IconName::Sun } else { IconName::Moon })
                                    .tooltip("切换主题")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.toggle_theme(cx);
                                    })),
                            )
                            .child(
                                Button::new("settings")
                                    .ghost()
                                    .xsmall()
                                    .icon(IconName::Settings)
                                    .tooltip("设置")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.open_settings(cx);
                                    })),
                            )
                            .child(SidebarToggleButton::new().collapsed(self.rail).on_click(
                                cx.listener(|this, _, _, cx| {
                                    this.rail = !this.rail;
                                    cx.notify();
                                }),
                            )),
                    ),
            )
    }

    fn terminal(&self, cx: &Context<Self>) -> impl IntoElement {
        let mono = cx.theme().mono_font_family.clone();
        v_flex()
            .flex_1()
            .min_h_0()
            .bg(rgb(0x0b0e14))
            .p_4()
            .gap_0p5()
            .font_family(mono)
            .text_size(px(13.0))
            .line_height(px(20.0))
            .children(TERM_LINES.iter().map(|line| term_line(line)))
    }

    fn terminal_status(&self, cx: &Context<Self>) -> impl IntoElement {
        let success = cx.theme().success;
        let muted = cx.theme().muted_foreground;
        let bg = cx.theme().tab_bar;
        let border = cx.theme().border;

        h_flex()
            .h(px(26.0))
            .flex_shrink_0()
            .px_3()
            .gap_2()
            .items_center()
            .bg(bg)
            .border_t_1()
            .border_color(border)
            .child(div().size(px(6.0)).rounded_full().bg(success))
            .child(Label::new("Claude Code · 工作中").text_xs())
            .child(
                Label::new("正在把工作台主界面迁移到 gpui-kit 组件")
                    .text_xs()
                    .text_color(muted),
            )
            .child(div().flex_1())
            .child(Label::new("⏵⏵ accept edits on").text_xs().text_color(muted))
    }

    fn dock(&mut self, border: Hsla, cx: &mut Context<Self>) -> impl IntoElement {
        let bg = cx.theme().sidebar;
        v_flex()
            .w(px(330.0))
            .h_full()
            .flex_shrink_0()
            .bg(bg)
            .border_l_1()
            .border_color(border)
            .child(self.dock_tabs(cx))
            .child(match self.dock_tab {
                DockTab::Files => self.files_panel().into_any_element(),
                DockTab::Search => self.search_panel(cx).into_any_element(),
                DockTab::Git => self.git_panel(cx).into_any_element(),
            })
    }

    fn dock_tabs(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let border = cx.theme().border;
        h_flex()
            .h(px(38.0))
            .flex_shrink_0()
            .items_center()
            .gap_0p5()
            .px_2()
            .border_b_1()
            .border_color(border)
            .children(
                [
                    (DockTab::Files, "FILES"),
                    (DockTab::Search, "SEARCH"),
                    (DockTab::Git, "GIT"),
                ]
                .into_iter()
                .map(|(tab, label)| {
                    let active = self.dock_tab == tab;
                    Button::new(SharedString::from(format!("dock-{label}")))
                        .ghost()
                        .xsmall()
                        .label(label)
                        .when(active, |this| this.secondary())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.dock_tab = tab;
                            cx.notify();
                        }))
                }),
            )
            .child(div().flex_1())
            .child(
                Button::new("refresh")
                    .ghost()
                    .xsmall()
                    .icon(IconName::RefreshCw),
            )
    }

    fn files_panel(&self) -> impl IntoElement {
        div().flex_1().min_h_0().py_2().child(Tree::new(
            &self.files,
            |_ix, entry: &TreeEntry, selected, _window, cx| {
                let icon = if entry.is_folder() {
                    if entry.is_expanded() {
                        IconName::FolderOpen
                    } else {
                        IconName::Folder
                    }
                } else if entry.item().label.ends_with(".rs") {
                    IconName::FileCode
                } else {
                    IconName::FileText
                };
                ListItem::new(entry.item().id.clone())
                    .selected(selected)
                    .h(px(26.0))
                    .pl(px(10.0 + entry.depth() as f32 * 14.0))
                    .child(
                        h_flex()
                            .w_full()
                            .gap_2()
                            .items_center()
                            .child(Icon::new(icon).xsmall().text_color(if entry.is_folder() {
                                cx.theme().primary
                            } else {
                                cx.theme().muted_foreground
                            }))
                            .child(Label::new(entry.item().label.clone()).text_xs()),
                    )
            },
        ))
    }

    fn search_panel(&self, cx: &Context<Self>) -> impl IntoElement {
        let query = self.search.read(cx).value().to_lowercase();
        let muted = cx.theme().muted_foreground;
        let accent = cx.theme().accent;
        let hits: Vec<_> = SEARCH_HITS
            .iter()
            .filter(|(path, symbol, _)| {
                query.is_empty()
                    || path.to_lowercase().contains(&query)
                    || symbol.to_lowercase().contains(&query)
            })
            .collect();

        v_flex()
            .flex_1()
            .min_h_0()
            .p_3()
            .gap_3()
            .child(
                v_flex()
                    .gap_2()
                    .child(
                        h_flex().gap_2().child(Input::new(&self.search)).child(
                            Button::new("run-search")
                                .primary()
                                .small()
                                .icon(IconName::Search)
                                .label("搜索"),
                        ),
                    )
                    .child(
                        Label::new(format!("{} 个结果 · 用时 42 ms", hits.len()))
                            .text_xs()
                            .text_color(muted),
                    ),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .gap_1()
                    .children(
                        hits.into_iter()
                            .enumerate()
                            .map(|(ix, (path, symbol, line))| {
                                v_flex()
                                    .id(("hit", ix))
                                    .px_2()
                                    .py_1()
                                    .gap_0p5()
                                    .rounded_md()
                                    .hover(move |this| this.bg(accent))
                                    .cursor_pointer()
                                    .child(Label::new(*path).text_xs().text_color(muted))
                                    .child(
                                        h_flex()
                                            .gap_1()
                                            .items_center()
                                            .child(Icon::new(IconName::FileCode).xsmall())
                                            .child(Label::new(*symbol).text_sm())
                                            .child(
                                                Label::new(format!("  {line}"))
                                                    .text_xs()
                                                    .text_color(muted),
                                            ),
                                    )
                            }),
                    ),
            )
    }

    fn git_panel(&self, cx: &Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let border = cx.theme().border;
        v_flex()
            .flex_1()
            .min_h_0()
            .py_2()
            .child(
                h_flex()
                    .px_3()
                    .py_1()
                    .gap_2()
                    .items_center()
                    .child(Label::new("更改 (4)").text_xs().font_semibold())
                    .child(div().flex_1())
                    .child(Label::new("git").text_xs().text_color(muted)),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .child(List::new(&self.git).size_full()),
            )
            .child(
                h_flex()
                    .px_3()
                    .py_2()
                    .border_t_1()
                    .border_color(border)
                    .child(
                        Button::new("commit")
                            .primary()
                            .small()
                            .icon(IconName::GitBranch)
                            .label("Commit"),
                    ),
            )
    }

    fn status_bar(&self, cx: &Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        StatusBar::new()
            .left(
                h_flex()
                    .gap_3()
                    .items_center()
                    .child(
                        h_flex()
                            .gap_1()
                            .items_center()
                            .child(Icon::new(IconName::GitBranch))
                            .child(Label::new(WORKSPACES[self.active_ws].branch).text_xs()),
                    )
                    .child(
                        h_flex()
                            .gap_1()
                            .items_center()
                            .child(div().size(px(6.0)).rounded_full().bg(cx.theme().success))
                            .child(Label::new("Claude Code · 工作中").text_xs()),
                    ),
            )
            .right(
                h_flex()
                    .gap_3()
                    .items_center()
                    .child(Label::new("UTF-8").text_xs().text_color(muted))
                    .child(Label::new("LF").text_xs().text_color(muted))
                    .child(Label::new("Ln 42, Col 17").text_xs().text_color(muted))
                    .child(Label::new("Rust").text_xs().text_color(muted))
                    .child(
                        Label::new(concat!("v", env!("CARGO_PKG_VERSION"), "-demo"))
                            .text_xs()
                            .text_color(muted),
                    ),
            )
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn term_line(segments: &[TermSeg]) -> impl IntoElement {
    h_flex().children(segments.iter().map(|(text, color)| {
        div()
            .text_color(Hsla::from(rgb(*color)))
            .child(SharedString::from(*text))
    }))
}

fn mock_file_tree() -> TreeItem {
    TreeItem::new("cob-deck", "cob-deck")
        .expanded(true)
        .child(
            TreeItem::new("crates", "crates").expanded(true).children([
                TreeItem::new("crates/cob-term-core", "cob-term-core")
                    .expanded(true)
                    .children([
                        TreeItem::new("crates/cob-term-core/src", "src")
                            .expanded(true)
                            .children([
                                TreeItem::new("crates/cob-term-core/src/ghostty", "ghostty"),
                                TreeItem::new(
                                    "crates/cob-term-core/src/terminal.rs",
                                    "terminal.rs",
                                ),
                            ]),
                        TreeItem::new("crates/cob-term-core/Cargo.toml", "Cargo.toml"),
                    ]),
                TreeItem::new("crates/cob-session", "cob-session"),
            ]),
        )
        .child(
            TreeItem::new("apps", "apps").expanded(true).children([
                TreeItem::new("apps/desktop", "desktop"),
                TreeItem::new("apps/kit-demo", "kit-demo")
                    .expanded(true)
                    .child(TreeItem::new("apps/kit-demo/src/main.rs", "main.rs")),
            ]),
        )
        .child(TreeItem::new("docs", "docs"))
        .child(TreeItem::new("Cargo.toml", "Cargo.toml"))
}

// ---------------------------------------------------------------------------
// Main
// ---------------------------------------------------------------------------

fn main() {
    gpui_kit::application()
        .with_assets(gpui_kit::assets::AllAssets)
        .run(|cx: &mut App| {
            gpui_kit::init(cx);
            cx.set_global(DemoPrefs::default());
            Theme::change(ThemeMode::Dark, None, cx);

            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                        None,
                        size(px(1440.0), px(900.0)),
                        cx,
                    ))),
                    window_min_size: Some(size(px(980.0), px(620.0))),
                    ..TitleBar::window_options()
                },
                cx,
                |window, cx| cx.new(|cx| KitDemo::new(window, cx)),
            )
            .expect("failed to open the gpui-kit demo window");
            cx.activate(true);
        });
}
