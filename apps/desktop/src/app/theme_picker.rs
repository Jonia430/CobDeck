//! The picker owns a local preview. Only a click or Enter writes preferences.
use super::*;
use crate::theme::{self, ThemePackage};
use gpui_kit::component::{
    Theme,
    popover::{Popover, PopoverState},
};

pub(super) fn setting() -> SettingItem {
    let field = SettingField::<SharedString>::render(|options, window, cx| {
        let selected = cx.global::<Prefs>().theme_package();
        let name = selected.label(crate::i18n::is_english());
        let focus = window.use_keyed_state("theme-grid-focus", cx, |_, cx| cx.focus_handle());
        let focus = focus.read(cx).clone();
        Popover::new("theme-popover")
            .anchor(Anchor::TopRight)
            .track_focus(&focus)
            .trigger(
                Button::new("v1-theme-picker")
                    .outline()
                    .with_size(options.size())
                    .disabled(options.is_disabled())
                    .accessibility_label(format!("{} {name}", tr("主题")))
                    .child(h_flex().gap_2().child(swatch(selected, cx)).child(name))
                    .dropdown_caret(true),
            )
            .content(move |_, window, cx| {
                let popover = cx.entity().downgrade();
                window.use_keyed_state("theme-grid", cx, |_, _| Picker {
                    focus: focus.clone(),
                    popover,
                    preview: selected,
                    colors: selected.preview_theme(),
                })
            })
    });
    SettingItem::new(tr("主题"), field).keywords(
        theme::catalog()
            .iter()
            .flat_map(|item| [item.label(true), item.label(false)]),
    )
}

struct Picker {
    focus: FocusHandle,
    popover: WeakEntity<PopoverState>,
    preview: &'static ThemePackage,
    colors: Theme,
}

fn column(dark: bool) -> impl Iterator<Item = (usize, &'static ThemePackage)> {
    theme::catalog()
        .iter()
        .enumerate()
        .filter(move |(_, item)| item.is_dark() == dark)
}

fn neighbor(current: &ThemePackage, key: &str) -> Option<&'static ThemePackage> {
    let dark = current.is_dark();
    let row = column(dark).position(|(_, t)| t.id == current.id)?;
    let count = column(dark).count();
    let (side, index) = match key {
        "up" => (dark, (row + count - 1) % count),
        "down" => (dark, (row + 1) % count),
        "home" => (dark, 0),
        "end" => (dark, count - 1),
        "left" => (true, row),
        "right" => (false, row),
        _ => return None,
    };
    column(side)
        .nth(index)
        .or_else(|| column(side).last())
        .map(|(_, t)| t)
}

impl Picker {
    fn preview(&mut self, item: &'static ThemePackage, cx: &mut Context<Self>) {
        if self.preview.id != item.id {
            self.preview = item;
            self.colors = item.preview_theme();
            cx.notify();
        }
    }

    fn choose(&self, item: &ThemePackage, window: &mut Window, cx: &mut Context<Self>) {
        let _ = self
            .popover
            .update(cx, |popup, cx| popup.dismiss(window, cx));
        if cx.global::<Prefs>().theme_package().id != item.id {
            prefs::update(cx, |prefs| prefs.theme = item.id.clone().into());
        }
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.modifiers != Modifiers::default() {
            return;
        }
        let key = event.keystroke.key.as_str();
        if matches!(key, "enter" | "space") {
            self.choose(self.preview, window, cx);
        } else if let Some(item) = neighbor(self.preview, key) {
            self.preview(item, cx);
        } else {
            return;
        }
        cx.stop_propagation();
    }

    fn choices(&self, dark: bool, cx: &Context<Self>) -> Div {
        let active = cx.global::<Prefs>().theme_package();
        let english = crate::i18n::is_english();
        let (icon, label) = if dark {
            (IconName::Moon, tr("深色"))
        } else {
            (IconName::Sun, tr("浅色"))
        };
        v_flex()
            .flex_1()
            .min_w_0()
            .gap(px(2.0))
            .child(
                h_flex()
                    .h(px(28.0))
                    .px_2()
                    .gap_2()
                    .text_xs()
                    .font_medium()
                    .text_color(cx.theme().muted_foreground)
                    .child(Icon::new(icon).xsmall())
                    .child(label),
            )
            .children(column(dark).map(|(index, item)| {
                let selected = item.id == active.id;
                let label = item.label(english);
                Button::new(("theme-choice", index))
                    .ghost()
                    .small()
                    .tab_stop(false)
                    .w_full()
                    .px_2()
                    .accessibility_label(label)
                    .aria_selected(selected)
                    .when(self.preview.id == item.id, |row| {
                        row.bg(cx.theme().sidebar_accent)
                    })
                    .child(
                        h_flex()
                            .w_full()
                            .gap_2()
                            .child(swatch(item, cx))
                            .child(div().flex_1().min_w_0().truncate().text_left().child(label))
                            .when(selected, |row| {
                                row.child(
                                    Icon::new(IconName::Check)
                                        .small()
                                        .text_color(cx.theme().primary),
                                )
                            }),
                    )
                    .on_hover(cx.listener(move |this, over: &bool, _, cx| {
                        if *over {
                            this.preview(item, cx);
                        }
                    }))
                    .on_click(cx.listener(move |this, _, window, cx| this.choose(item, window, cx)))
            }))
    }
}

impl Render for Picker {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Keep room for the check mark beside long names at large UI sizes.
        let width = (cx.global::<Prefs>().ui_font_size * 29.0).max(432.0);
        v_flex()
            .id("theme-grid")
            .debug_selector(|| "theme-grid".into())
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key_down))
            .w(px(width).min(window.viewport_size().width - px(64.0)))
            .gap_2()
            .child(sample(self.preview, &self.colors, cx))
            .child(
                h_flex()
                    .items_start()
                    .gap_3()
                    .child(self.choices(true, cx))
                    .child(self.choices(false, cx)),
            )
    }
}

fn swatch(item: &ThemePackage, cx: &App) -> Div {
    let (background, primary) = item.swatch();
    div()
        .flex_none()
        .w(px(22.0))
        .h(px(16.0))
        .rounded(px(4.0))
        .bg(linear_gradient(
            125.0,
            linear_color_stop(background, 0.56),
            linear_color_stop(primary, 0.60),
        ))
        .border_1()
        .border_color(cx.theme().foreground.opacity(0.15))
}

/// Reuse one small workspace so every palette is compared against identical content.
fn sample(item: &ThemePackage, theme: &Theme, cx: &App) -> Div {
    let [background, foreground, cursor, command] = item.terminal_sample();
    let editor_style = &theme.highlight_theme.style;
    let syntax = &editor_style.syntax;
    let font_size = (cx.global::<Prefs>().ui_font_size * 0.85).clamp(12.0, 16.0);
    let radius = (cx.theme().radius - px(1.0)).max(px(0.0));
    let token = |kind: &str, text: &'static str| {
        div()
            .text_color(
                syntax
                    .style(kind)
                    .and_then(|s| s.color)
                    .unwrap_or(theme.foreground),
            )
            .child(text)
    };
    let file = |icon, name: &'static str, active| {
        h_flex()
            .h(px(24.0))
            .px(px(7.0))
            .gap(px(6.0))
            .rounded(px(4.0))
            .when(active, |row| {
                row.bg(theme.sidebar_accent)
                    .text_color(theme.sidebar_accent_foreground)
            })
            .child(Icon::new(icon).size(px(13.0)))
            .child(name)
    };
    let tree = v_flex()
        .flex_none()
        .w(px(font_size * 10.5))
        .h_full()
        .justify_center()
        .px(px(7.0))
        .gap(px(2.0))
        .bg(theme.sidebar)
        .rounded_tl(radius)
        .rounded_bl(radius)
        .text_color(theme.sidebar_foreground)
        .border_r_1()
        .border_color(theme.sidebar_border)
        .child(file(IconName::FolderOpen, "cob-deck", false))
        .child(file(IconName::FileCode, "main.rs", true))
        .child(file(IconName::FileCog, "Cargo.toml", false));
    let code_line = |n: &'static str| {
        h_flex().child(
            div()
                .w(px(25.0))
                .text_color(
                    editor_style
                        .editor_line_number
                        .unwrap_or(theme.muted_foreground),
                )
                .child(n),
        )
    };
    let editor = v_flex()
        .flex_1()
        .min_w_0()
        .h_full()
        .text_color(editor_style.editor_foreground.unwrap_or(theme.foreground))
        .font_family(crate::fonts::family())
        .child(
            v_flex()
                .flex_1()
                .justify_center()
                .pl(px(16.0))
                .line_height(px(font_size * 1.46))
                .child(
                    code_line("1")
                        .child(token("keyword", "fn "))
                        .child(token("function", "main"))
                        .child("() {"),
                )
                .child(
                    code_line("2")
                        .child(token("function", "  println!"))
                        .child("(")
                        .child(token("string", "\"CobDeck\""))
                        .child(");"),
                )
                .child(code_line("3").child("}")),
        )
        .child(
            h_flex()
                .h(px(32.0))
                .px(px(14.0))
                .gap(px(7.0))
                .border_t_1()
                .border_color(theme.border)
                .bg(background)
                .rounded_br(radius)
                .text_color(foreground)
                .child(
                    Icon::new(IconName::ChevronRight)
                        .size(px(14.0))
                        .text_color(cursor),
                )
                .child(div().text_color(command).child("cargo"))
                .child("run")
                .child(div().w(px(6.0)).h(px(13.0)).bg(cursor)),
        );
    h_flex()
        .debug_selector(|| {
            if item.id == cx.global::<Prefs>().theme_package().id {
                "theme-preview-current".into()
            } else {
                "theme-preview-candidate".into()
            }
        })
        .h(px(54.0 + font_size * 5.0))
        .w_full()
        .flex_none()
        .text_size(px(font_size))
        .bg(theme.background)
        .rounded(cx.theme().radius)
        .overflow_hidden()
        .border_1()
        .border_color(cx.theme().border)
        .child(tree)
        .child(editor)
}
