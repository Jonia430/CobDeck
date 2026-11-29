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
//! 4. images — a workspace-relative local image resolves to its canonical
//!    path and is handed to `TextView` through its image-source hook; remote,
//!    HTTP and data URLs stay alt text because the resolver runs during layout
//!    and must stay synchronous (no SFTP read or network fetch).

use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::Range;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use gpui::prelude::*;
use gpui::{
    AnyElement, ElementId, FontWeight, HighlightStyle, Hsla, ImageSource, SharedString,
    StyleRefinement, TextStyleRefinement, div, px, rems, rgb,
};
use gpui_base::text::{CodeBlock, TextView, TextViewStyle};

use cob_theme::SyntaxToken;

use crate::syntax::{Lang, scan_line};
use crate::theme::ThemeSnapshot;

/// Previewing a huge file would stall the frame; the text editor truncates at
/// 5 MB, this keeps the renderer well below that.
pub const MAX_PREVIEW_BYTES: usize = 512 * 1024;

/// A single image larger than this stays alt text: decoding it would stall the
/// preview for no benefit.
const MAX_PREVIEW_IMAGE_BYTES: u64 = 32 * 1024 * 1024;

/// A fenced code block's highlights, keyed to the code the block carries.
type CodeBlockHighlighter = dyn Fn(&CodeBlock) -> Vec<(Range<usize>, HighlightStyle)> + Send + Sync;

/// State the preview keeps across frames.
///
/// The parsed document lives inside `TextView`'s own keyed state, which
/// re-parses only when the text changes. Two things still have to survive our
/// per-frame rebuilds:
///
/// * the source we hand over — image rewriting walks the whole document and
///   stats its local images, so it runs once per source key and the resulting
///   `SharedString` and image map are cloned on every later frame;
/// * the code highlighter — `TextView` re-highlights every code block whenever
///   the closure it was given is a different `Arc`, so it is built once per
///   theme revision and handed back unchanged.
#[derive(Default)]
pub struct PreviewCache {
    highlighter: RefCell<Option<(u64, Arc<CodeBlockHighlighter>)>>,
    source: RefCell<Option<CachedSource>>,
}

struct CachedSource {
    /// The identity the pre-KIT-1 parse cache used: the id keeps two tabs
    /// apart, the version catches an edit, the length catches a reload that
    /// kept the version, and the two paths catch a tab reopened from another
    /// workspace.
    key: SourceKey,
    text: SharedString,
    images: Arc<HashMap<String, PathBuf>>,
}

/// Everything that changes how a document's images resolve.
#[derive(Clone, PartialEq, Eq)]
struct SourceKey {
    id: u64,
    version: u64,
    len: usize,
    base_dir: Option<PathBuf>,
    root: Option<PathBuf>,
}

/// Where a document's relative image URLs resolve from.
///
/// Both fields are `None` for a remote document: its images live on the SSH
/// host and reading them needs an asynchronous SFTP request, so they stay alt
/// text.
#[derive(Clone, Copy)]
pub struct ImageBases<'a> {
    pub base_dir: Option<&'a Path>,
    pub root: Option<&'a Path>,
}

impl PreviewCache {
    /// Forget everything (the preview was closed, or the theme changed under
    /// it).
    pub fn clear(&self) {
        *self.highlighter.borrow_mut() = None;
        *self.source.borrow_mut() = None;
    }

    /// The text handed to `TextView` plus the local image map its resolver
    /// reads, or `None` when the document is too large.
    fn source(
        &self,
        id: u64,
        version: u64,
        markdown: &str,
        bases: ImageBases<'_>,
    ) -> Option<(SharedString, Arc<HashMap<String, PathBuf>>)> {
        if markdown.len() > MAX_PREVIEW_BYTES {
            return None;
        }
        let key = SourceKey {
            id,
            version,
            len: markdown.len(),
            base_dir: bases.base_dir.map(Path::to_path_buf),
            root: bases.root.map(Path::to_path_buf),
        };
        {
            let cached = self.source.borrow();
            if let Some(cached) = cached.as_ref()
                && cached.key == key
            {
                return Some((cached.text.clone(), cached.images.clone()));
            }
        }
        let (text, images) = images_to_alt_text(markdown, bases);
        let text = SharedString::from(text);
        let images = Arc::new(images);
        *self.source.borrow_mut() = Some(CachedSource {
            key,
            text: text.clone(),
            images: images.clone(),
        });
        Some((text, images))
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
    bases: ImageBases<'_>,
) -> AnyElement {
    let Some((source, images)) = cache.source(id, version, markdown, bases) else {
        return render_too_large(theme);
    };
    TextView::markdown(ElementId::Name("markdown-preview".into()), source)
        .style(preview_style(theme, code_font))
        .shared_code_block_highlighter(cache.highlighter(theme))
        .image_source(move |uri| match images.get(uri.as_str()) {
            Some(path) => ImageSource::from(path.as_path()),
            None => transparent_image(),
        })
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

/// Rewrite every `![alt](url)` outside fenced code and inline code spans.
///
/// A local image that resolves inside the workspace keeps its syntax and is
/// recorded in the returned map for `TextView`'s resolver; everything else
/// (remote, HTTP, data, missing or escaping paths) becomes its alt text, so an
/// unloadable path never paints an empty box. Code is left untouched so a
/// fence that demonstrates image syntax still reads as source.
fn images_to_alt_text(markdown: &str, bases: ImageBases<'_>) -> (String, HashMap<String, PathBuf>) {
    let mut out = String::with_capacity(markdown.len());
    let mut images = HashMap::new();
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
        out.push_str(&replace_images_in_line(body, bases, &mut images));
        out.push_str(newline);
    }
    (out, images)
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

fn replace_images_in_line(
    line: &str,
    bases: ImageBases<'_>,
    images: &mut HashMap<String, PathBuf>,
) -> String {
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
            && let Some(image) = image_at(rest)
        {
            match local_image_path(bases, image.url) {
                Some(path) => {
                    images.insert(image.url.to_string(), path);
                    out.push_str(&rest[..image.consumed]);
                }
                None => out.push_str(image.alt),
            }
            index += image.consumed;
            continue;
        }
        let ch = rest.chars().next().unwrap_or_default();
        out.push(ch);
        index += ch.len_utf8();
    }
    out
}

struct ImageRef<'a> {
    alt: &'a str,
    url: &'a str,
    /// Bytes `![alt](url)` occupies at the start of the source.
    consumed: usize,
}

/// Alt text, URL and length of `![alt](url)`, when `source` starts with a
/// complete image.
fn image_at(source: &str) -> Option<ImageRef<'_>> {
    let label_end = source[2..].find(']')? + 2;
    let after = source[label_end + 1..].strip_prefix('(')?;
    let close = after.find(')')?;
    Some(ImageRef {
        alt: &source[2..label_end],
        url: &after[..close],
        // `![` + label + `]` + `(` + url + `)`
        consumed: label_end + close + 3,
    })
}

/// Canonical path of a local image under the workspace root.
///
/// The preview only loads images it can prove stay inside the workspace: an
/// absolute path, a `..` component (rejected lexically, like the filesystem
/// APIs) or a symlink that resolves elsewhere all fall back to alt text.
fn local_image_path(bases: ImageBases<'_>, url: &str) -> Option<PathBuf> {
    let base_dir = bases.base_dir?;
    let root = bases.root?;
    let url = url.trim();
    if url.is_empty() || url.starts_with('#') || url.starts_with("data:") || url.contains("://") {
        return None;
    }
    let path = Path::new(url);
    if path.is_absolute()
        || path.components().any(|component| {
            matches!(
                component,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        })
    {
        return None;
    }
    if !is_image_extension(path.extension().and_then(|ext| ext.to_str())) {
        return None;
    }
    let root = root.canonicalize().ok()?;
    let candidate = base_dir.join(path).canonicalize().ok()?;
    let metadata = candidate.metadata().ok()?;
    (candidate.starts_with(&root)
        && metadata.is_file()
        && metadata.len() <= MAX_PREVIEW_IMAGE_BYTES)
        .then_some(candidate)
}

/// Extensions GPUI's image cache can decode.
fn is_image_extension(extension: Option<&str>) -> bool {
    matches!(
        extension.map(str::to_ascii_lowercase).as_deref(),
        Some(
            "png"
                | "jpg"
                | "jpeg"
                | "webp"
                | "gif"
                | "svg"
                | "bmp"
                | "ico"
                | "tif"
                | "tiff"
                | "pbm"
                | "ppm"
                | "pgm"
        )
    )
}

/// A 1x1 transparent PNG for an image node the line rewriter did not
/// recognize (a reference-style or HTML image). It must not fall through to
/// `ImageSource`'s URI path, which would make GPUI fetch remote images.
fn transparent_image() -> ImageSource {
    const PNG: &[u8] = &[
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F,
        0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x01, 0x73, 0x52, 0x47, 0x42, 0x00, 0xAE, 0xCE, 0x1C,
        0xE9, 0x00, 0x00, 0x00, 0x04, 0x67, 0x41, 0x4D, 0x41, 0x00, 0x00, 0xB1, 0x8F, 0x0B, 0xFC,
        0x61, 0x05, 0x00, 0x00, 0x00, 0x09, 0x70, 0x48, 0x59, 0x73, 0x00, 0x00, 0x16, 0x25, 0x00,
        0x00, 0x16, 0x25, 0x01, 0x49, 0x52, 0x24, 0xF0, 0x00, 0x00, 0x00, 0x0B, 0x49, 0x44, 0x41,
        0x54, 0x18, 0x57, 0x63, 0x60, 0x00, 0x02, 0x00, 0x00, 0x05, 0x00, 0x01, 0xAA, 0xD5, 0xC8,
        0x51, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
    ];
    ImageSource::Image(Arc::new(gpui::Image::from_bytes(
        gpui::ImageFormat::Png,
        PNG.to_vec(),
    )))
}

fn rgba(hex: u32) -> Hsla {
    Hsla::from(rgb(hex))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn alt_text(markdown: &str) -> String {
        images_to_alt_text(
            markdown,
            ImageBases {
                base_dir: None,
                root: None,
            },
        )
        .0
    }

    fn temp_workspace(name: &str) -> PathBuf {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "cobdeck-markdown-{}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed),
            name
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp workspace");
        dir
    }

    #[test]
    fn a_document_without_a_local_root_renders_alt_text() {
        assert_eq!(
            alt_text("before ![overview](docs/overview.png) after"),
            "before overview after"
        );
        let (text, images) = images_to_alt_text(
            "![overview](docs/overview.png)",
            ImageBases {
                base_dir: None,
                root: None,
            },
        );
        assert_eq!(text, "overview");
        assert!(images.is_empty());
    }

    #[test]
    fn a_local_image_keeps_its_syntax_and_resolves() {
        let root = temp_workspace("local-image");
        std::fs::create_dir_all(root.join("docs")).unwrap();
        let image = root.join("docs").join("overview.png");
        std::fs::write(&image, b"png placeholder").unwrap();
        let (text, images) = images_to_alt_text(
            "before ![shot](docs/overview.png) after",
            ImageBases {
                base_dir: Some(&root),
                root: Some(&root),
            },
        );
        assert_eq!(text, "before ![shot](docs/overview.png) after");
        assert_eq!(
            images.get("docs/overview.png"),
            Some(&image.canonicalize().unwrap())
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn unresolvable_images_stay_alt_text() {
        let root = temp_workspace("unresolvable");
        std::fs::write(root.join("note.txt"), b"not an image").unwrap();
        std::fs::write(root.join("broken.png"), b"png placeholder").unwrap();
        let (text, images) = images_to_alt_text(
            "![a](../outside.png) ![b](/abs/outside.png) ![c](missing.png) \
             ![d](note.txt) ![e](https://example.com/x.png) \
             ![f](data:image/png;base64,AAAA) ![g](broken.png)",
            ImageBases {
                base_dir: Some(&root),
                root: Some(&root),
            },
        );
        assert_eq!(text, "a b c d e f ![g](broken.png)");
        assert_eq!(images.len(), 1);
        assert!(images.contains_key("broken.png"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn image_syntax_inside_code_stays_literal() {
        let source = "```\n![a](b)\n```\n\n`![a](b)`\n";
        let rendered = alt_text(source);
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
            assert_eq!(alt_text(source), source);
        }
    }

    #[test]
    fn an_ordinary_link_is_not_an_image() {
        assert_eq!(alt_text("[a](b)"), "[a](b)");
    }

    #[test]
    fn an_oversized_document_is_never_rendered() {
        let cache = PreviewCache::default();
        let bases = ImageBases {
            base_dir: None,
            root: None,
        };
        let huge = "a".repeat(MAX_PREVIEW_BYTES + 1);
        assert!(cache.source(1, 0, &huge, bases).is_none());
        assert!(cache.source(1, 1, "small", bases).is_some());
    }

    #[test]
    fn the_rewritten_source_follows_the_tab_and_its_version() {
        // Rewriting walks the whole document, so it is cached per
        // `(tab, version, length, image bases)`; a new version, another tab or
        // another workspace must produce its own text instead of reusing the
        // previous one.
        let cache = PreviewCache::default();
        let bases = ImageBases {
            base_dir: None,
            root: None,
        };
        let source = "![a](b)";
        assert_eq!(cache.source(1, 0, source, bases).unwrap().0.as_str(), "a");
        assert_eq!(cache.source(1, 0, source, bases).unwrap().0.as_str(), "a");
        assert_eq!(
            cache.source(1, 1, "![c](d)", bases).unwrap().0.as_str(),
            "c"
        );
        assert_eq!(
            cache.source(2, 0, "![e](f)", bases).unwrap().0.as_str(),
            "e"
        );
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
