//! Small pieces of shell chrome. All colours come from the active package.

use crate::i18n::{tr, tr_args};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, Icon, Sizable as _, StyledExt as _, empty::EmptyMedia, h_flex, label::Label,
};
use gpui_kit::prelude::*;
use gpui_kit::{App, Div, Hsla, IntoElement, div, px, rems};

pub(crate) fn divider(cx: &App) -> Div {
    div()
        .flex_shrink_0()
        .w(px(1.0))
        .h(px(16.0))
        .bg(cx.theme().border)
}

pub(crate) fn title_button_tooltip(label: String, shortcut: Option<&str>) -> String {
    match shortcut.map(str::trim).filter(|chord| !chord.is_empty()) {
        Some(chord) => tr_args(
            "{label}（{shortcut}）",
            &[("label", label), ("shortcut", chord.to_string())],
        ),
        None => label,
    }
}

/// Keep just the leading path flexible so the project name survives an
/// ellipsis. The root can be a Windows or POSIX path, regardless of the OS.
fn path_parts(root: &str) -> (&str, &str) {
    root.rfind(['/', '\\'])
        .filter(|&at| at + 1 < root.len())
        .map_or(("", root), |at| root.split_at(at + 1))
}

pub(crate) fn location(
    root: &str,
    remote: Option<String>,
    compact: bool,
    cx: &App,
) -> impl IntoElement {
    let muted = cx.theme().muted_foreground;
    let show_host = !compact || remote.is_some() || root.is_empty();
    let (icon, host, tint) = match remote {
        Some(label) => (IconName::Server, label, cx.theme().primary),
        None => (IconName::Monitor, tr("本地"), muted),
    };
    let (parent, name) = path_parts(root);

    h_flex()
        .min_w_0()
        .overflow_hidden()
        .gap_2()
        .text_xs()
        .child(Icon::new(icon).small().flex_shrink_0().text_color(tint))
        .when(show_host, |row| {
            row.child(
                div()
                    .min_w_0()
                    .max_w(rems(14.0))
                    .truncate()
                    .text_color(tint)
                    .child(host),
            )
            .when(!root.is_empty(), |row| {
                row.child(Icon::new(IconName::ChevronRight).xsmall().text_color(muted))
            })
        })
        .when(!root.is_empty(), |row| {
            row.child(
                h_flex()
                    .min_w_0()
                    .overflow_hidden()
                    .when(!compact, |path| {
                        path.child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_color(muted)
                                .child(parent.to_owned()),
                        )
                    })
                    .child(
                        div()
                            .min_w_0()
                            .max_w_full()
                            .when(!compact, |name| name.flex_shrink_0())
                            .truncate()
                            .font_medium()
                            .child(name.to_owned()),
                    ),
            )
        })
}

/// A count is secondary to both the label and the existing agent status lamp.
pub(crate) fn count(value: usize, cx: &App) -> impl IntoElement {
    let text = if value > 999 {
        "999+".to_string()
    } else {
        value.to_string()
    };
    h_flex()
        .flex_shrink_0()
        .justify_center()
        .h(rems(1.125))
        .min_w(rems(1.125))
        .px_1()
        .rounded(cx.theme().radius)
        .bg(cx.theme().foreground.opacity(0.075))
        .child(
            Label::new(text)
                .text_color(cx.theme().muted_foreground)
                .text_size(rems(0.6875))
                .font_semibold(),
        )
}

pub(crate) fn empty_icon(icon: IconName, color: Hsla, cx: &App) -> EmptyMedia {
    EmptyMedia::new()
        .size_10()
        .rounded(cx.theme().radius_lg)
        .bg(color.opacity(0.10))
        .child(Icon::new(icon).size_5().text_color(color))
}

pub(crate) fn theme_sample(theme: &crate::theme::ThemePackage, cx: &App) -> Div {
    let [sidebar, selected, primary, background, text] = theme.workspace_sample();
    h_flex()
        .flex_shrink_0()
        .h(px(24.0))
        .rounded(cx.theme().radius)
        .overflow_hidden()
        .border_1()
        .border_color(cx.theme().border)
        .bg(background)
        .child(
            h_flex().h_full().px(px(3.0)).bg(sidebar).child(
                div()
                    .w(px(24.0))
                    .h(px(14.0))
                    .rounded(px(2.0))
                    .bg(selected)
                    .border_l_2()
                    .border_color(primary),
            ),
        )
        .child(
            h_flex()
                .px(px(6.0))
                .gap(px(5.0))
                .child(
                    Icon::new(IconName::Terminal)
                        .size(px(14.0))
                        .text_color(primary),
                )
                .child(
                    div()
                        .text_size(px(13.0))
                        .font_medium()
                        .text_color(text)
                        .child("Aa"),
                )
                .child(div().w(px(12.0)).h(px(14.0)).rounded(px(2.0)).bg(primary)),
        )
}

/// A file keeps its glyph across the explorer, search results, Git and tabs.
fn file_glyph(path: &str) -> IconName {
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    if name.eq_ignore_ascii_case("LICENSE") {
        return IconName::ScrollText;
    }
    let extension = name.rsplit_once('.').map_or("", |(_, ext)| ext);
    match extension.to_ascii_lowercase().as_str() {
        "md" | "mdx" | "rst" => IconName::BookOpen,
        "json" | "jsonc" | "jsonl" => IconName::FileBraces,
        "toml" | "yaml" | "yml" | "ini" | "env" | "conf" => IconName::FileCog,
        "lock" => IconName::FileLock,
        "png" | "jpg" | "jpeg" | "gif" | "svg" | "bmp" | "webp" | "ico" => IconName::FileImage,
        "sh" | "bash" | "zsh" | "ps1" | "bat" | "cmd" => IconName::SquareTerminal,
        "rs" | "ts" | "tsx" | "js" | "jsx" | "css" | "html" | "py" | "go" | "c" | "h" | "cpp"
        | "hpp" | "java" | "cs" | "lua" | "rb" | "vue" => IconName::FileCode,
        _ => IconName::FileText,
    }
}

pub(crate) fn file_icon(path: &str, cx: &App) -> Icon {
    let theme = cx.theme();
    let glyph = file_glyph(path);
    let tint = match glyph {
        IconName::BookOpen => theme.blue,
        IconName::FileBraces | IconName::FileCog => theme.yellow,
        IconName::FileImage => theme.magenta,
        IconName::FileCode | IconName::SquareTerminal => theme.cyan,
        _ => theme.muted_foreground,
    };
    Icon::new(glyph).small().text_color(tint)
}

#[cfg(test)]
mod tests {
    use super::{IconName, file_glyph, path_parts};

    #[test]
    fn file_icons_use_the_basename_and_ignore_extension_case() {
        assert_eq!(file_glyph("src/lib.rs"), IconName::FileCode);
        assert_eq!(file_glyph(r"docs\README.MD"), IconName::BookOpen);
        assert_eq!(file_glyph("dir.rs/LICENSE"), IconName::ScrollText);
        assert_eq!(file_glyph(".env"), IconName::FileCog);
        assert_eq!(file_glyph("asset.PNG"), IconName::FileImage);
        assert_eq!(file_glyph("dir.ts/no-extension"), IconName::FileText);
    }

    #[test]
    fn location_keeps_the_project_name_and_separator_for_either_host() {
        assert_eq!(path_parts(r"D:\工作\cob-deck"), (r"D:\工作\", "cob-deck"));
        assert_eq!(path_parts("/home/me/项目"), ("/home/me/", "项目"));
        for root in ["", "/", r"C:\", "workspace"] {
            assert_eq!(path_parts(root), ("", root));
        }
    }
}
