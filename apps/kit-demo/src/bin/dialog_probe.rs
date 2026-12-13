#![cfg_attr(windows, windows_subsystem = "windows")]

//! Minimal probe: does the gpui-kit Root dialog layer paint under gpui-fast?
//!
//! Run without env vars for plain `WindowOptions::default()`; run with
//! `PROBE_TITLEBAR=1` to use `TitleBar::window_options()` like the demo does.

use gpui_kit::component::{
    ActiveTheme as _, TitleBar, WindowExt as _,
    button::Button,
    button::ButtonVariants as _,
    h_flex,
    label::Label,
    setting::{SettingField, SettingGroup, SettingItem, SettingPage, Settings},
    v_flex,
};
use gpui_kit::prelude::*;
use gpui_kit::*;

struct Probe {
    custom_titlebar: bool,
}

impl Render for Probe {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let open = |window: &mut Window, cx: &mut App| {
            window.open_dialog(cx, |dialog, _, _| {
                dialog.title("Probe dialog").child(Label::new(
                    "If you can read this, the Root dialog layer paints.",
                ))
            });
            eprintln!(
                "[probe] has_active_dialog = {}",
                window.has_active_dialog(cx)
            );
        };

        let body = v_flex()
            .flex_1()
            .size_full()
            .items_center()
            .justify_center()
            .gap_3()
            .child(Label::new(if self.custom_titlebar {
                "WindowOptions: TitleBar::window_options()"
            } else {
                "WindowOptions: default"
            }))
            .child(
                Button::new("open")
                    .primary()
                    .label("Open dialog")
                    .on_click(move |_, window, cx| open(window, cx)),
            )
            .child(
                Button::new("open-settings")
                    .label("Open settings dialog")
                    .on_click(|_, window, cx| {
                        window.open_dialog(cx, |dialog, _, _| {
                            let settings = Settings::new("probe-settings").page(
                                SettingPage::new("外观").group(
                                    SettingGroup::new().title("主题").item(SettingItem::new(
                                        "配色模式",
                                        SettingField::dropdown(
                                            vec![(
                                                SharedString::from("深色"),
                                                SharedString::from("深色"),
                                            )],
                                            |_| SharedString::from("深色"),
                                            |_, _| {},
                                        ),
                                    )),
                                ),
                            );
                            dialog
                                .title("设置")
                                .width(px(880.0))
                                .child(div().h(px(560.0)).child(settings))
                        });
                        eprintln!("[probe] settings active = {}", window.has_active_dialog(cx));
                    }),
            );

        let root = div()
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground);

        if self.custom_titlebar {
            root.child(
                TitleBar::new().child(h_flex().gap_2().child(Label::new("dialog probe").text_sm())),
            )
            .child(body)
        } else {
            root.child(body)
        }
    }
}

fn main() {
    let custom_titlebar = std::env::var_os("PROBE_TITLEBAR").is_some();
    gpui_kit::application()
        .with_assets(gpui_kit::assets::AllAssets)
        .run(move |cx: &mut App| {
            gpui_kit::init(cx);
            if std::env::var_os("PROBE_DARK").is_some() {
                gpui_kit::component::Theme::change(gpui_kit::component::ThemeMode::Dark, None, cx);
            }
            let bounds =
                WindowBounds::Windowed(Bounds::centered(None, size(px(640.0), px(420.0)), cx));
            let options = if custom_titlebar {
                WindowOptions {
                    window_bounds: Some(bounds),
                    ..TitleBar::window_options()
                }
            } else {
                WindowOptions {
                    window_bounds: Some(bounds),
                    ..Default::default()
                }
            };

            gpui_kit::open_window(options, cx, move |_, cx| {
                cx.new(|_| Probe { custom_titlebar })
            })
            .expect("failed to open probe window");
            cx.activate(true);
        });
}
