//! Markdown preview, rendered by `gpui_base`'s `TextView` (KIT-1).
//!
//! The hand-written parser, block model and per-block renderer that used to
//! live here were replaced by the component library: `TextView` parses the
//! document, lays out headings/lists/quotes/tables/code, virtualizes long
//! documents and owns selection. What stays ours is the bridge between it and
//! the rest of the app:
//!
//! 1. the size cap — previewing a huge file would still stall the frame, and
//!    the editor itself truncates far above this;
//! 2. the theme — `TextView` has no access to `ThemeSnapshot`, so colours and
//!    heading sizes are mapped here once per paint;
//! 3. fenced-code colouring — the same zero-dependency `syntax` scanner the
//!    editor uses, cached per theme revision so a repaint does not rescan
//!    every block;
//! 4. images — GPUI's URI loader only fetches over HTTP, so a document's
//!    relative image paths cannot load; the alt text is shown instead, which
//!    is what the previous renderer did.

use std::cell::RefCell;
use std::ops::Range;
use std::sync::Arc;

use gpui::prelude::*;
use gpui::{
    AnyElement, ElementId, FontWeight, HighlightStyle, Hsla, SharedString, StyleRefinement,
    TextStyleRefinement, div, px, rems, rgb,
};
use gpui_base::text::{CodeBlock, TextView, TextViewStyle};

use cob_theme::SyntaxToken;

use crate::syntax::{Lang, scan_line};
use crate::theme::ThemeSnapshot;

/// Previewing a huge file would stall the frame; the text editor truncates at
/// 5 MB, this keeps the renderer well below that.
pub const MAX_PREVIEW_BYTES: usize = 512 * 1024;

/// A fenced code block's highlights, keyed to the code the block carries.
type CodeBlockHighlighter = dyn Fn(&CodeBlock) -> Vec<(Range<usize>, HighlightStyle)> + Send + Sync;

/// State the preview keeps across frames.
///
/// The parsed document lives inside `TextView`'s own keyed state, which
/// re-parses only when the text changes. Two things still have to survive our
/// per-frame rebuilds:
///
/// * the source we hand over — image alt-text rewriting walks the whole
///   document, so it runs once per `(tab, version, length)` and the resulting
///   `SharedString` is cloned (a refcount bump) on every later frame;
/// * the code highlighter — `TextView` re-highlights every code block whenever
///   the closure it was given is a different `Arc`, so it is built once per
///   theme revision and handed back unchanged.
#[derive(Default)]
pub struct PreviewCache {
    highlighter: RefCell<Option<(u64, Arc<CodeBlockHighlighter>)>>,
    source: RefCell<Option<CachedSource>>,
}

struct CachedSource {
    /// `(tab id, version, byte length)`, the same identity the pre-KIT-1 parse
    /// cache used: the id keeps two tabs apart, the version catches an edit
    /// and the length catches a reload that kept the version.
    key: (u64, u64, usize),
    text: SharedString,
}

impl PreviewCache {
    /// Forget everything (the preview was closed, or the theme changed under
    /// it).
    pub fn clear(&self) {
        *self.highlighter.borrow_mut() = None;
        *self.source.borrow_mut() = None;
    }

    /// The text handed to `TextView`, or `None` when the document is too
    /// large.
    fn source(&self, id: u64, version: u64, markdown: &str) -> Option<SharedString> {
        if markdown.len() > MAX_PREVIEW_BYTES {
            return None;
        }
        let key = (id, version, markdown.len());
        {
            let cached = self.source.borrow();
            if let Some(cached) = cached.as_ref()
                && cached.key == key
            {
                return Some(cached.text.clone());
            }
        }
        let text = SharedString::from(images_to_alt_text(markdown));
        *self.source.borrow_mut() = Some(CachedSource {
            key,
            text: text.clone(),
        });
        Some(text)
    }

    fn highlighter(&self, theme: &ThemeSnapshot) -> Arc<CodeBlockHighlighter> {
        {
            let cached = self.highlighter.borrow();
            if let Some((revision, highlighter)) = cached.as_ref()
                && *revision == theme.revision
            {
                return highlighter.clone();
            }
        }
        let syntax = *theme.syntax();
        let highlighter: Arc<CodeBlockHighlighter> = Arc::new(move |block| {
            code_block_ranges(block)
                .into_iter()
                .map(|(range, token)| {
                    (
                        range,
                        HighlightStyle {
                            color: Some(rgba(syntax.get(token))),
                            ..Default::default()
                        },
                    )
                })
                .collect()
        });
        *self.highlighter.borrow_mut() = Some((theme.revision, highlighter.clone()));
        highlighter
    }
}

/// Push the current snapshot into `gpui_base`'s global theme.
///
/// `TextView` draws its own scrollbar and takes the default table/code
/// typography from that global. Leaving it at the light default would paint a
/// near-black scrollbar thumb over a dark preview, so the fields the preview
/// reads are mapped here; nothing else of the component library uses it.
pub fn install_base_theme(theme: &ThemeSnapshot, cx: &mut gpui::App) {
    let base = gpui_base::Theme::global_mut(cx);
    base.appearance = if theme.data.scheme.is_dark() {
        gpui_base::ThemeAppearance::Dark
    } else {
        gpui_base::ThemeAppearance::Light
    };
    base.tokens.colors.foreground = rgba(theme.text);
    base.tokens.colors.background = rgba(theme.panel);
    base.tokens.colors.primary = rgba(theme.accent);
    base.tokens.colors.border = rgba(theme.border_soft);
    base.tokens.colors.muted_foreground = rgba(theme.text_secondary);
    base.tokens.colors.selection = rgba(theme.selection());
}

/// The preview body for `markdown`.
///
/// `code_font` is the terminal/code family: the preview body inherits the
/// editor's code font (as it did before KIT-1), and fenced blocks reset to it
/// explicitly because `TextView` would otherwise use its own theme's mono
/// font.
pub fn render_preview(
    theme: &ThemeSnapshot,
    cache: &PreviewCache,
    id: u64,
    version: u64,
    markdown: &str,
    code_font: &SharedString,
) -> AnyElement {
    let Some(source) = cache.source(id, version, markdown) else {
        return render_too_large(theme);
    };
    TextView::markdown(ElementId::Name("markdown-preview".into()), source)
        .style(preview_style(theme, code_font))
        .shared_code_block_highlighter(cache.highlighter(theme))
        .selectable(true)
        .scrollable(true)
        .text_sm()
        .p_4()
        .w_full()
        .flex_1()
        .min_h(px(0.0))
        .into_any_element()
}

/// The notice shown instead of a document that is too large to parse.
pub fn render_too_large(theme: &ThemeSnapshot) -> AnyElement {
    div()
        .p_4()
        .text_sm()
        .text_color(rgba(theme.muted))
        .child(format!(
            "Preview is disabled for files over {} KB.",
            MAX_PREVIEW_BYTES / 1024
        ))
        .into_any_element()
}

fn preview_style(theme: &ThemeSnapshot, code_font: &SharedString) -> TextViewStyle {
    let code = crate::fonts::code_font(code_font.clone());
    let code_text = TextStyleRefinement {
        font_family: Some(code.family),
        font_features: Some(code.features),
        font_fallbacks: code.fallbacks,
        font_size: Some(rems(0.75).into()),
        color: Some(rgba(theme.text_secondary)),
        ..Default::default()
    };

    let border = Some(px(1.0).into());
    let radius = Some(px(theme.metrics().radius_md).into());
    let code_block = StyleRefinement {
        background: Some(rgba(theme.panel).into()),
        border_widths: gpui::EdgesRefinement {
            top: border,
            right: border,
            bottom: border,
            left: border,
        },
        border_color: Some(rgba(theme.border_soft)),
        corner_radii: gpui::CornersRefinement {
            top_left: radius,
            top_right: radius,
            bottom_right: radius,
            bottom_left: radius,
        },
        text: code_text,
        ..Default::default()
    };

    let table_cell = StyleRefinement {
        text: TextStyleRefinement {
            font_size: Some(rems(0.75).into()),
            color: Some(rgba(theme.text_secondary)),
            ..Default::default()
        },
        ..Default::default()
    };
    let table_head = StyleRefinement {
        background: Some(rgba(theme.panel).into()),
        text: TextStyleRefinement {
            font_size: Some(rems(0.75).into()),
            font_weight: Some(FontWeight::SEMIBOLD),
            color: Some(rgba(theme.text)),
            ..Default::default()
        },
        ..Default::default()
    };

    TextViewStyle::default()
        .with_foreground(rgba(theme.text))
        .with_muted_foreground(rgba(theme.text_secondary))
        .with_link(rgba(theme.accent))
        .with_selection(rgba(theme.selection()))
        .with_code_background(rgba(theme.panel))
        .with_border(rgba(theme.border_soft))
        .with_heading(|level| {
            let (size, weight) = match level {
                1 => (26.0, FontWeight::BOLD),
                2 => (21.0, FontWeight::BOLD),
                3 => (18.0, FontWeight::SEMIBOLD),
                4 => (16.0, FontWeight::SEMIBOLD),
                _ => (14.0, FontWeight::SEMIBOLD),
            };
            StyleRefinement {
                text: TextStyleRefinement {
                    font_size: Some(crate::ui::ui_size(size).into()),
                    font_weight: Some(weight),
                    ..Default::default()
                },
                ..Default::default()
            }
        })
        .with_code_block(code_block)
        .with_table_head(table_head)
        .with_table_cell(table_cell)
}

/// Token ranges of a fenced block, relative to the whole block's code.
///
/// The scanner works one line at a time, so each line's ranges are shifted by
/// the bytes before it. Unknown or missing languages produce no ranges, which
/// leaves the block in the plain code colour.
fn code_block_ranges(block: &CodeBlock) -> Vec<(Range<usize>, SyntaxToken)> {
    let Some(lang) = block.lang().and_then(|lang| Lang::from_hint(&lang)) else {
        return Vec::new();
    };
    let code = block.code();
    let mut spans = Vec::new();
    let mut offset = 0usize;
    for line in code.split_inclusive('\n') {
        let text = line.strip_suffix('\n').unwrap_or(line);
        let text = text.strip_suffix('\r').unwrap_or(text);
        for (range, token) in scan_line(text, lang) {
            spans.push(((offset + range.start)..(offset + range.end), token));
        }
        offset += line.len();
    }
    spans
}

/// Replace every `![alt](url)` outside fenced code and inline code spans with
/// its alt text.
///
/// The preview shows alt text instead of loading images (see the module
/// comment); dropping the image element also keeps an unloadable local path
/// from painting an empty box. Code is left untouched so a fence that
/// demonstrates image syntax still reads as source.
fn images_to_alt_text(markdown: &str) -> String {
    let mut out = String::with_capacity(markdown.len());
    let mut fence: Option<&str> = None;
    for line in markdown.split_inclusive('\n') {
        let (body, newline) = match line.strip_suffix('\n') {
            Some(body) => (body, "\n"),
            None => (line, ""),
        };
        let trimmed = body.trim_start();
        if let Some(marker) = fence {
            out.push_str(body);
            out.push_str(newline);
            if trimmed.starts_with(marker) {
                fence = None;
            }
            continue;
        }
        if let Some(marker) = fence_marker(trimmed) {
            fence = Some(marker);
            out.push_str(body);
            out.push_str(newline);
            continue;
        }
        out.push_str(&replace_images_in_line(body));
        out.push_str(newline);
    }
    out
}

fn fence_marker(trimmed: &str) -> Option<&'static str> {
    if trimmed.starts_with("```") {
        Some("```")
    } else if trimmed.starts_with("~~~") {
        Some("~~~")
    } else {
        None
    }
}

fn replace_images_in_line(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut index = 0;
    let mut in_code = false;
    while index < line.len() {
        let rest = &line[index..];
        if rest.starts_with('`') {
            let run = rest.chars().take_while(|ch| *ch == '`').count();
            out.push_str(&rest[..run]);
            if run == 1 {
                in_code = !in_code;
            }
            index += run;
            continue;
        }
        if !in_code
            && rest.starts_with("![")
            && let Some((alt, consumed)) = image_at(rest)
        {
            out.push_str(alt);
            index += consumed;
            continue;
        }
        let ch = rest.chars().next().unwrap_or_default();
        out.push(ch);
        index += ch.len_utf8();
    }
    out
}

/// Alt text and the bytes `![alt](url)` occupies, when `source` starts with a
/// complete image.
fn image_at(source: &str) -> Option<(&str, usize)> {
    let label_end = source[2..].find(']')? + 2;
    let after = source[label_end + 1..].strip_prefix('(')?;
    let close = after.find(')')?;
    // `![` + label + `]` + `(` + url + `)`
    Some((&source[2..label_end], label_end + 2 + close + 1))
}

fn rgba(hex: u32) -> Hsla {
    Hsla::from(rgb(hex))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_image_renders_its_alt_text() {
        assert_eq!(
            images_to_alt_text("before ![overview](docs/overview.png) after"),
            "before overview after"
        );
    }

    #[test]
    fn image_syntax_inside_code_stays_literal() {
        let source = "```\n![a](b)\n```\n\n`![a](b)`\n";
        let rendered = images_to_alt_text(source);
        assert!(
            rendered.contains("```\n![a](b)\n```"),
            "a fenced block keeps its source: {rendered:?}"
        );
        assert!(
            rendered.contains("`![a](b)`"),
            "an inline code span keeps its source: {rendered:?}"
        );
    }

    #[test]
    fn an_unclosed_image_stays_literal() {
        for source in ["![a", "![a](", "![a]"] {
            assert_eq!(images_to_alt_text(source), source);
        }
    }

    #[test]
    fn an_ordinary_link_is_not_an_image() {
        assert_eq!(images_to_alt_text("[a](b)"), "[a](b)");
    }

    #[test]
    fn an_oversized_document_is_never_rendered() {
        let cache = PreviewCache::default();
        let huge = "a".repeat(MAX_PREVIEW_BYTES + 1);
        assert!(cache.source(1, 0, &huge).is_none());
        assert!(cache.source(1, 1, "small").is_some());
    }

    #[test]
    fn the_rewritten_source_follows_the_tab_and_its_version() {
        // Rewriting walks the whole document, so it is cached per
        // `(tab, version, length)`; a new version or another tab must produce
        // its own text instead of reusing the previous one.
        let cache = PreviewCache::default();
        let source = "![a](b)";
        assert_eq!(cache.source(1, 0, source).unwrap().as_str(), "a");
        assert_eq!(cache.source(1, 0, source).unwrap().as_str(), "a");
        assert_eq!(cache.source(1, 1, "![c](d)").unwrap().as_str(), "c");
        assert_eq!(cache.source(2, 0, "![e](f)").unwrap().as_str(), "e");
    }

    #[test]
    fn code_highlights_are_relative_to_the_whole_block() {
        let block = CodeBlock::from_code("let x = 1;\n// done\n", Some("rust"));
        let ranges = code_block_ranges(&block);
        let code = block.code();
        let keyword = ranges
            .iter()
            .find(|(_, token)| *token == SyntaxToken::Keyword)
            .expect("a Rust fence highlights `let`");
        assert_eq!(&code[keyword.0.clone()], "let");
        let comment = ranges
            .iter()
            .find(|(_, token)| *token == SyntaxToken::Comment)
            .expect("a Rust fence highlights its comment");
        assert_eq!(&code[comment.0.clone()], "// done");
        // The second line's ranges start after the first line's newline, so
        // the highlighter can feed them to the whole block unchanged.
        assert_eq!(comment.0.start, "let x = 1;\n".len());
    }

    #[test]
    fn a_fence_without_a_known_language_has_no_highlights() {
        let block = CodeBlock::from_code("plain text", Some("not-a-language"));
        assert!(code_block_ranges(&block).is_empty());
        let block = CodeBlock::from_code("plain text", None::<&str>);
        assert!(code_block_ranges(&block).is_empty());
    }
}
