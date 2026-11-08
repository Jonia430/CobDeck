//! A small Markdown renderer for the editor's preview mode.
//!
//! It covers what project docs actually use: ATX headings, paragraphs with
//! inline code / bold / italic / links, bullet and numbered lists, block
//! quotes, fenced code blocks, horizontal rules and pipe tables. Anything else
//! is shown as literal text rather than dropped.

use std::ops::Range;
use std::rc::Rc;

use gpui::prelude::*;
use gpui::{
    AnyElement, FontStyle, FontWeight, HighlightStyle, Hsla, InteractiveText, StyledText,
    UnderlineStyle, div, px, rgb,
};

use crate::fonts::TERMINAL_FONT_FAMILY;
use crate::syntax::Lang;

/// Previewing a huge file would stall the frame; the text editor truncates at
/// 5 MB, this keeps the renderer well below that.
const MAX_PREVIEW_BYTES: usize = 512 * 1024;

/// One block of a Markdown document.
#[derive(Debug, PartialEq)]
pub enum Block {
    Heading {
        level: usize,
        text: String,
    },
    Paragraph(String),
    Quote(Vec<String>),
    List {
        ordered: bool,
        /// First number of an ordered list, as written in the source. Bullet
        /// lists ignore it.
        start: usize,
        items: Vec<ListItem>,
    },
    Code {
        /// The fence's info string (`rust` in ```` ```rust ````), when the
        /// scanner recognises it.
        lang: Option<Lang>,
        lines: Vec<String>,
    },
    Rule,
    Table {
        header: Vec<String>,
        rows: Vec<Vec<String>>,
    },
}

#[derive(Debug, PartialEq)]
pub struct ListItem {
    pub depth: usize,
    pub text: String,
}

/// Inline emphasis inside a block of text.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SpanStyle {
    Bold,
    Italic,
    Code,
    Link,
    Image,
}

/// Parsed blocks for the preview pane.
///
/// GPUI rebuilds the element tree on every frame, but the parse result only
/// depends on the document. Caching it turns a per-frame re-parse of up to
/// 512 KB into a pointer clone; the elements themselves still have to be
/// rebuilt because a `Frame` always paints a fresh tree.
#[derive(Default)]
pub struct PreviewCache {
    cached: std::cell::RefCell<Option<(PreviewKey, Rc<Vec<Block>>)>>,
}

/// Identity of a parsed document: the tab it belongs to, its edit version and
/// its byte length. File paths repeat across tabs, so the id is part of the
/// key; the length catches a reload that kept the version.
type PreviewKey = (u64, u64, usize);

impl PreviewCache {
    /// Parsed document, or `None` when the file is too large to preview.
    pub fn blocks(&self, id: u64, version: u64, markdown: &str) -> Option<Rc<Vec<Block>>> {
        if markdown.len() > MAX_PREVIEW_BYTES {
            return None;
        }
        let key = (id, version, markdown.len());
        let mut cached = self.cached.borrow_mut();
        if let Some((cached_key, blocks)) = cached.as_ref()
            && *cached_key == key
        {
            return Some(blocks.clone());
        }
        let blocks = Rc::new(parse(markdown));
        *cached = Some((key, blocks.clone()));
        Some(blocks)
    }

    /// Forget the cached document (the preview was closed).
    pub fn clear(&self) {
        *self.cached.borrow_mut() = None;
    }
}

/// The notice shown instead of a document that is too large to parse.
pub fn render_too_large(theme: &crate::theme::ThemeSnapshot) -> AnyElement {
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

/// Render already parsed blocks into a column of elements that wraps at
/// `width`.
pub fn render_blocks(
    theme: &crate::theme::ThemeSnapshot,
    blocks: &[Block],
    width: f32,
) -> AnyElement {
    if blocks.is_empty() {
        return div()
            .p_4()
            .text_sm()
            .text_color(rgba(theme.muted))
            .child("Nothing to preview")
            .into_any_element();
    }
    let mut children = Vec::with_capacity(blocks.len());
    // Link hitboxes need a stable id per rendered link; the block walk gives
    // each one a unique, deterministic slot.
    let mut link_id = 0usize;
    for block in blocks {
        children.push(render_block(theme, block, &mut link_id));
    }
    // A definite width is what makes the paragraphs wrap; inside a scroll
    // container a percentage resolves against the content width instead.
    div()
        .flex()
        .flex_col()
        .gap_3()
        .p_4()
        .w(px(width))
        .text_sm()
        .text_color(rgba(theme.text))
        .children(children)
        .into_any_element()
}

fn render_block(
    theme: &crate::theme::ThemeSnapshot,
    block: &Block,
    link_id: &mut usize,
) -> AnyElement {
    match block {
        Block::Heading { level, text } => heading(theme, *level, text, link_id),
        Block::Paragraph(text) => paragraph(theme, text, link_id),
        Block::Quote(lines) => quote(theme, lines, link_id),
        Block::List {
            ordered,
            start,
            items,
        } => list(theme, *ordered, *start, items, link_id),
        Block::Code { lang, lines } => code(theme, *lang, lines),
        Block::Rule => div()
            .h(px(1.0))
            .w_full()
            .bg(rgba(theme.border))
            .into_any_element(),
        Block::Table { header, rows } => table(theme, header, rows, link_id),
    }
}

fn heading(
    theme: &crate::theme::ThemeSnapshot,
    level: usize,
    text: &str,
    link_id: &mut usize,
) -> AnyElement {
    let (size, weight) = match level {
        1 => (26.0, FontWeight::BOLD),
        2 => (21.0, FontWeight::BOLD),
        3 => (18.0, FontWeight::SEMIBOLD),
        4 => (16.0, FontWeight::SEMIBOLD),
        _ => (14.0, FontWeight::SEMIBOLD),
    };
    let (plain, spans, links) = inline(text);
    div()
        .text_size(px(size))
        .font_weight(weight)
        .text_color(rgba(theme.text))
        .when(level <= 2, |this| {
            this.pb_1()
                .border_b_1()
                .border_color(rgba(theme.border_soft))
        })
        .child(styled(theme, plain, &spans, &links, link_id))
        .into_any_element()
}

fn paragraph(theme: &crate::theme::ThemeSnapshot, text: &str, link_id: &mut usize) -> AnyElement {
    let (plain, spans, links) = inline(text);
    div()
        .text_sm()
        .text_color(rgba(theme.text))
        .child(styled(theme, plain, &spans, &links, link_id))
        .into_any_element()
}

fn quote(theme: &crate::theme::ThemeSnapshot, lines: &[String], link_id: &mut usize) -> AnyElement {
    let mut children = Vec::with_capacity(lines.len());
    for line in lines {
        let (plain, spans, links) = inline(line);
        children.push(
            div()
                .text_sm()
                .text_color(rgba(theme.text_secondary))
                .child(styled(theme, plain, &spans, &links, link_id))
                .into_any_element(),
        );
    }
    div()
        .flex()
        .gap_2()
        .child(
            div()
                .w(px(3.0))
                .flex_shrink_0()
                .bg(rgba(theme.accent_border)),
        )
        .child(
            div()
                .flex_1()
                // Flex items default to a min-width of `auto`, which for a
                // line of text is its unwrapped width; without this the quote
                // would clip instead of wrap.
                .min_w(px(0.0))
                .flex()
                .flex_col()
                .gap_1()
                .children(children),
        )
        .into_any_element()
}

fn list(
    theme: &crate::theme::ThemeSnapshot,
    ordered: bool,
    start: usize,
    items: &[ListItem],
    link_id: &mut usize,
) -> AnyElement {
    let mut children = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        let marker = if ordered {
            format!("{}.", start + index)
        } else {
            "•".to_string()
        };
        let (plain, spans, links) = inline(&item.text);
        children.push(
            div()
                .flex()
                .items_start()
                .gap_2()
                .pl(px(12.0 * item.depth as f32))
                .child(
                    div()
                        .w(px(18.0))
                        .flex_shrink_0()
                        .text_sm()
                        .text_color(rgba(theme.muted))
                        .child(marker),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .text_sm()
                        .text_color(rgba(theme.text))
                        .child(styled(theme, plain, &spans, &links, link_id)),
                )
                .into_any_element(),
        );
    }
    div()
        .flex()
        .flex_col()
        .gap_1()
        .children(children)
        .into_any_element()
}

fn code(theme: &crate::theme::ThemeSnapshot, lang: Option<Lang>, lines: &[String]) -> AnyElement {
    let mut children = Vec::with_capacity(lines.len());
    for line in lines {
        children.push(code_line(theme, lang, line));
    }
    div()
        .p_2()
        .rounded_md()
        .bg(rgba(theme.panel))
        .border_1()
        .border_color(rgba(theme.border_soft))
        .font_family(TERMINAL_FONT_FAMILY)
        .flex()
        .flex_col()
        .children(children)
        .into_any_element()
}

/// One line of a fenced block, coloured with the theme's `[syntax]` tokens
/// when the fence named a language the scanner knows. An unknown or missing
/// language renders in the plain code colour, which is also what a line full
/// of prose will look like.
fn code_line(theme: &crate::theme::ThemeSnapshot, lang: Option<Lang>, line: &str) -> AnyElement {
    let mut text = StyledText::new(if line.is_empty() {
        " ".to_string()
    } else {
        line.to_string()
    });
    if let Some(lang) = lang {
        let syntax = theme.syntax();
        text = text.with_highlights(crate::syntax::scan_line(line, lang).into_iter().map(
            |(range, token)| {
                (
                    range,
                    HighlightStyle {
                        color: Some(rgba(syntax.get(token))),
                        ..Default::default()
                    },
                )
            },
        ));
    }
    div()
        .text_xs()
        .text_color(rgba(theme.text_secondary))
        .child(text)
        .into_any_element()
}

/// GFM lets a row carry more cells than the separator declared; render the
/// widest row instead of silently dropping the extra cells.
fn table_columns(header: &[String], rows: &[Vec<String>]) -> usize {
    rows.iter()
        .map(Vec::len)
        .max()
        .unwrap_or(0)
        .max(header.len())
        .max(1)
}

fn table(
    theme: &crate::theme::ThemeSnapshot,
    header: &[String],
    rows: &[Vec<String>],
    link_id: &mut usize,
) -> AnyElement {
    let columns = table_columns(header, rows);
    let mut children = Vec::new();
    let mut head = div().flex().bg(rgba(theme.panel));
    for index in 0..columns {
        head = head.child(table_cell(
            theme,
            header.get(index).map(String::as_str).unwrap_or(""),
            true,
            link_id,
        ));
    }
    children.push(head.into_any_element());
    for row in rows {
        let mut cells = div()
            .flex()
            .border_t_1()
            .border_color(rgba(theme.border_soft));
        for index in 0..columns {
            cells = cells.child(table_cell(
                theme,
                row.get(index).map(String::as_str).unwrap_or(""),
                false,
                link_id,
            ));
        }
        children.push(cells.into_any_element());
    }
    div()
        .flex()
        .flex_col()
        .border_1()
        .border_color(rgba(theme.border_soft))
        .rounded_md()
        .overflow_hidden()
        .children(children)
        .into_any_element()
}

fn table_cell(
    theme: &crate::theme::ThemeSnapshot,
    text: &str,
    header: bool,
    link_id: &mut usize,
) -> AnyElement {
    let (plain, spans, links) = inline(text);
    div()
        .flex_1()
        .min_w(px(0.0))
        .px_2()
        .py_1()
        .text_xs()
        .when(header, |this| {
            this.font_weight(FontWeight::SEMIBOLD)
                .text_color(rgba(theme.text))
        })
        .when(!header, |this| this.text_color(rgba(theme.text_secondary)))
        .child(styled(theme, plain, &spans, &links, link_id))
        .into_any_element()
}

/// Build the styled text element for a block. The element's own text style
/// (size, colour) is inherited, only the spans override parts of it.
///
/// When the text contains links the result is an [`InteractiveText`] whose
/// link ranges open in the system browser; `link_id` keeps those hitboxes
/// stable across frames.
fn styled(
    theme: &crate::theme::ThemeSnapshot,
    plain: String,
    spans: &[(Range<usize>, SpanStyle)],
    links: &[(Range<usize>, String)],
    link_id: &mut usize,
) -> AnyElement {
    let text = StyledText::new(plain).with_highlights(
        spans
            .iter()
            .map(|(range, style)| (range.clone(), highlight(theme, *style))),
    );
    if links.is_empty() {
        return text.into_any_element();
    }
    let id = *link_id;
    *link_id += 1;
    let ranges: Vec<Range<usize>> = links.iter().map(|(range, _)| range.clone()).collect();
    let urls: Vec<String> = links.iter().map(|(_, url)| url.clone()).collect();
    InteractiveText::new(("markdown-link", id), text)
        .on_click(ranges, move |index, _window, cx| {
            if let Some(url) = urls.get(index) {
                cx.open_url(url);
            }
        })
        .into_any_element()
}

fn highlight(theme: &crate::theme::ThemeSnapshot, style: SpanStyle) -> HighlightStyle {
    match style {
        SpanStyle::Bold => HighlightStyle {
            font_weight: Some(FontWeight::BOLD),
            ..Default::default()
        },
        SpanStyle::Italic => HighlightStyle {
            font_style: Some(FontStyle::Italic),
            ..Default::default()
        },
        SpanStyle::Code => HighlightStyle {
            color: Some(rgba(theme.accent)),
            background_color: Some(rgba(theme.panel_alt)),
            ..Default::default()
        },
        SpanStyle::Link => HighlightStyle {
            color: Some(rgba(theme.accent)),
            underline: Some(UnderlineStyle {
                thickness: px(1.0),
                color: Some(rgba(theme.accent)),
                wavy: false,
            }),
            ..Default::default()
        },
        // Images are not loaded in the preview; show the alt text instead.
        SpanStyle::Image => HighlightStyle {
            color: Some(rgba(theme.muted)),
            font_style: Some(FontStyle::Italic),
            ..Default::default()
        },
    }
}

/// Split a Markdown document into blocks.
pub fn parse(markdown: &str) -> Vec<Block> {
    let lines: Vec<&str> = markdown.lines().collect();
    let mut blocks = Vec::new();
    let mut index = 0;
    while index < lines.len() {
        let trimmed = lines[index].trim();
        if trimmed.is_empty() {
            index += 1;
            continue;
        }
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            let fence = &trimmed[..3];
            let lang = Lang::from_hint(&trimmed[3..]);
            let mut code = Vec::new();
            index += 1;
            while index < lines.len() && !lines[index].trim_start().starts_with(fence) {
                code.push(lines[index].to_string());
                index += 1;
            }
            index += 1; // closing fence (or end of file)
            blocks.push(Block::Code { lang, lines: code });
            continue;
        }
        if let Some((level, text)) = atx_heading(trimmed) {
            blocks.push(Block::Heading {
                level,
                text: text.to_string(),
            });
            index += 1;
            continue;
        }
        if is_rule(trimmed) {
            blocks.push(Block::Rule);
            index += 1;
            continue;
        }
        if trimmed.starts_with('>') {
            let mut quote = Vec::new();
            while index < lines.len() {
                let Some(rest) = lines[index].trim().strip_prefix('>') else {
                    break;
                };
                quote.push(rest.trim_start().to_string());
                index += 1;
            }
            blocks.push(Block::Quote(quote));
            continue;
        }
        if let Some(first) = list_item(lines[index]) {
            let ordered = first.ordered;
            let start = first.number;
            let mut items = Vec::new();
            while index < lines.len() {
                if let Some(item) = list_item(lines[index]) {
                    if item.ordered != ordered {
                        break;
                    }
                    items.push(ListItem {
                        depth: item.depth,
                        text: item.text,
                    });
                    index += 1;
                } else if lines[index].trim().is_empty() {
                    // A blank line continues the list only when another item
                    // follows; otherwise it ends the list.
                    let mut next = index + 1;
                    while next < lines.len() && lines[next].trim().is_empty() {
                        next += 1;
                    }
                    if next < lines.len() && list_item(lines[next]).is_some() {
                        index = next;
                    } else {
                        break;
                    }
                } else {
                    break;
                }
            }
            blocks.push(Block::List {
                ordered,
                start,
                items,
            });
            continue;
        }
        if trimmed.starts_with('|')
            && index + 1 < lines.len()
            && is_table_separator(lines[index + 1].trim())
        {
            let header = table_cells(trimmed);
            index += 2;
            let mut rows = Vec::new();
            while index < lines.len() && lines[index].trim().starts_with('|') {
                rows.push(table_cells(lines[index].trim()));
                index += 1;
            }
            blocks.push(Block::Table { header, rows });
            continue;
        }
        let mut paragraph = Vec::new();
        while index < lines.len() {
            let line = lines[index].trim();
            if line.is_empty()
                || atx_heading(line).is_some()
                || is_rule(line)
                || line.starts_with('>')
                || line.starts_with("```")
                || line.starts_with("~~~")
                || line.starts_with('|')
                || list_item(lines[index]).is_some()
            {
                break;
            }
            paragraph.push(line.to_string());
            index += 1;
        }
        if paragraph.is_empty() {
            // The line starts a block we could not parse (a lone `|` row that
            // is not a table is the common case). Consume it as text so the
            // outer loop always makes progress instead of spinning forever.
            paragraph.push(lines[index].trim().to_string());
            index += 1;
        }
        blocks.push(Block::Paragraph(paragraph.join(" ")));
    }
    blocks
}

fn atx_heading(line: &str) -> Option<(usize, &str)> {
    let level = line.chars().take_while(|ch| *ch == '#').count();
    if level == 0 || level > 6 {
        return None;
    }
    let rest = line[level..].strip_prefix(' ')?;
    // A closing sequence of `#`s is decorative and must be preceded by space
    // (so `C#` keeps its `#`).
    let mut text = rest.trim();
    while text.ends_with('#') {
        let without = text.trim_end_matches('#');
        if without.is_empty() {
            text = "";
            break;
        }
        if without.ends_with(char::is_whitespace) {
            text = without.trim_end();
        } else {
            break;
        }
    }
    Some((level, text))
}

fn is_rule(line: &str) -> bool {
    let mut count = 0;
    for ch in line.chars() {
        match ch {
            '-' | '*' | '_' => count += 1,
            ' ' => {}
            _ => return false,
        }
    }
    count >= 3
}

struct ParsedItem {
    ordered: bool,
    /// The number written in the source; bullets carry 1.
    number: usize,
    depth: usize,
    text: String,
}

fn list_item(line: &str) -> Option<ParsedItem> {
    let indent = line.len() - line.trim_start().len();
    let text = line.trim_start();
    let (ordered, number, rest) = if let Some(rest) = text
        .strip_prefix("- ")
        .or_else(|| text.strip_prefix("* "))
        .or_else(|| text.strip_prefix("+ "))
    {
        (false, 1, rest)
    } else {
        let digits = text.chars().take_while(|ch| ch.is_ascii_digit()).count();
        if digits == 0 || digits > 3 {
            return None;
        }
        let number = text[..digits].parse::<usize>().ok()?;
        let rest = &text[digits..];
        let rest = rest.strip_prefix('.').or_else(|| rest.strip_prefix(')'))?;
        (true, number, rest.strip_prefix(' ')?)
    };
    Some(ParsedItem {
        ordered,
        number,
        depth: indent / 2,
        text: rest.trim().to_string(),
    })
}

fn is_table_separator(line: &str) -> bool {
    if !line.starts_with('|') {
        return false;
    }
    let cells = table_cells(line);
    !cells.is_empty()
        && cells.iter().all(|cell| {
            let cell = cell.strip_prefix(':').unwrap_or(cell);
            let cell = cell.strip_suffix(':').unwrap_or(cell);
            !cell.is_empty() && cell.chars().all(|ch| ch == '-')
        })
}

fn table_cells(line: &str) -> Vec<String> {
    line.trim()
        .trim_start_matches('|')
        .trim_end_matches('|')
        .split('|')
        .map(|cell| cell.trim().to_string())
        .collect()
}

/// Strip inline markup and return the plain text, the styled spans, and the
/// clickable link ranges with their targets.
///
/// Only `*` emphasis is understood: `_` is too common inside identifiers
/// (`COBDECK_STATE_DIR`) to treat as markup.
pub fn inline(
    source: &str,
) -> (
    String,
    Vec<(Range<usize>, SpanStyle)>,
    Vec<(Range<usize>, String)>,
) {
    let mut plain = String::with_capacity(source.len());
    let mut spans: Vec<(Range<usize>, SpanStyle)> = Vec::new();
    let mut links: Vec<(Range<usize>, String)> = Vec::new();
    let mut index = 0;
    while index < source.len() {
        let rest = &source[index..];
        let marker = if rest.starts_with("**") {
            Some(("**", SpanStyle::Bold))
        } else if rest.starts_with('`') {
            Some(("`", SpanStyle::Code))
        } else if rest.starts_with('*') {
            Some(("*", SpanStyle::Italic))
        } else {
            None
        };
        if let Some((marker, style)) = marker {
            let after = index + marker.len();
            if let Some(close) = source[after..].find(marker) {
                let inner = &source[after..after + close];
                if !inner.is_empty() {
                    let start = plain.len();
                    plain.push_str(inner);
                    spans.push((start..plain.len(), style));
                    index = after + close + marker.len();
                    continue;
                }
            }
        }
        if rest.starts_with("![") {
            if let Some(label_end) = rest.find(']') {
                if let Some(url) = rest[label_end + 1..].strip_prefix('(') {
                    if let Some(url_end) = url.find(')') {
                        let start = plain.len();
                        plain.push_str(&rest[2..label_end]);
                        spans.push((start..plain.len(), SpanStyle::Image));
                        index += label_end + url_end + 3;
                        continue;
                    }
                }
            }
        }
        if rest.starts_with('[') {
            if let Some(label_end) = rest.find(']') {
                let after_label = &rest[label_end + 1..];
                if let Some(url) = after_label.strip_prefix('(') {
                    if let Some(url_end) = url.find(')') {
                        let start = plain.len();
                        plain.push_str(&rest[1..label_end]);
                        spans.push((start..plain.len(), SpanStyle::Link));
                        links.push((
                            start..plain.len(),
                            rest[label_end + 2..label_end + 2 + url_end].to_string(),
                        ));
                        index += label_end + 1 + 1 + url_end + 1;
                        continue;
                    }
                }
            }
        }
        let ch = rest.chars().next().unwrap_or_default();
        plain.push(ch);
        index += ch.len_utf8();
    }
    (plain, spans, links)
}

fn rgba(hex: u32) -> Hsla {
    Hsla::from(rgb(hex))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paragraph_text(block: &Block) -> &str {
        match block {
            Block::Paragraph(text) => text,
            other => panic!("expected a paragraph, got {other:?}"),
        }
    }

    #[test]
    fn headings_get_their_level() {
        let blocks = parse("# One\n\n### Three ###\n");
        assert_eq!(
            blocks,
            vec![
                Block::Heading {
                    level: 1,
                    text: "One".to_string()
                },
                Block::Heading {
                    level: 3,
                    text: "Three".to_string()
                },
            ]
        );
    }

    #[test]
    fn paragraphs_join_soft_breaks_and_stop_at_blocks() {
        let blocks = parse("first line\nsecond line\n\n- item\n");
        assert_eq!(paragraph_text(&blocks[0]), "first line second line");
        assert_eq!(
            blocks[1],
            Block::List {
                ordered: false,
                start: 1,
                items: vec![ListItem {
                    depth: 0,
                    text: "item".to_string()
                }]
            }
        );
    }

    #[test]
    fn nested_lists_and_ordered_lists_keep_their_depth() {
        let blocks = parse("- one\n  - nested\n- two\n\n1. first\n2. second\n");
        assert_eq!(
            blocks[0],
            Block::List {
                ordered: false,
                start: 1,
                items: vec![
                    ListItem {
                        depth: 0,
                        text: "one".to_string()
                    },
                    ListItem {
                        depth: 1,
                        text: "nested".to_string()
                    },
                    ListItem {
                        depth: 0,
                        text: "two".to_string()
                    },
                ]
            }
        );
        assert_eq!(
            blocks[1],
            Block::List {
                ordered: true,
                start: 1,
                items: vec![
                    ListItem {
                        depth: 0,
                        text: "first".to_string()
                    },
                    ListItem {
                        depth: 0,
                        text: "second".to_string()
                    },
                ]
            }
        );
    }

    #[test]
    fn ordered_lists_keep_their_source_start_and_closing_hashes_are_removed() {
        let blocks = parse("3. three\n4. four\n\n## C#\n\n## Title ##\n");
        assert_eq!(
            blocks[0],
            Block::List {
                ordered: true,
                start: 3,
                items: vec![
                    ListItem {
                        depth: 0,
                        text: "three".to_string()
                    },
                    ListItem {
                        depth: 0,
                        text: "four".to_string()
                    },
                ]
            }
        );
        assert_eq!(
            blocks[1],
            Block::Heading {
                level: 2,
                text: "C#".to_string()
            }
        );
        assert_eq!(
            blocks[2],
            Block::Heading {
                level: 2,
                text: "Title".to_string()
            }
        );
    }

    #[test]
    fn table_columns_cover_the_widest_row() {
        let header = vec!["a".to_string(), "b".to_string()];
        let rows = vec![
            vec!["1".to_string(), "2".to_string()],
            vec!["3".to_string(), "4".to_string(), "5".to_string()],
        ];
        assert_eq!(table_columns(&header, &rows), 3);
        assert_eq!(table_columns(&header, &[]), 2);
    }

    #[test]
    fn fenced_code_keeps_its_lines_verbatim() {
        let blocks = parse("```rust\nlet x = 1;\n\n// done\n```\nafter\n");
        assert_eq!(
            blocks[0],
            Block::Code {
                lang: Some(Lang::Rust),
                lines: vec![
                    "let x = 1;".to_string(),
                    String::new(),
                    "// done".to_string()
                ]
            }
        );
        assert_eq!(paragraph_text(&blocks[1]), "after");
    }

    #[test]
    fn quotes_rule_and_table_are_recognised() {
        let blocks = parse("> note\n> again\n\n---\n\n| a | b |\n| --- | --- |\n| 1 | 2 |\n");
        assert_eq!(
            blocks[0],
            Block::Quote(vec!["note".to_string(), "again".to_string()])
        );
        assert_eq!(blocks[1], Block::Rule);
        assert_eq!(
            blocks[2],
            Block::Table {
                header: vec!["a".to_string(), "b".to_string()],
                rows: vec![vec!["1".to_string(), "2".to_string()]],
            }
        );
    }

    #[test]
    fn inline_markup_is_stripped_and_recorded() {
        let (plain, spans, links) =
            inline("a **bold** and `code` and *it* and [link](https://x.y)");
        assert_eq!(plain, "a bold and code and it and link");
        assert_eq!(
            links,
            vec![(
                plain.find("link").unwrap()..plain.len(),
                "https://x.y".to_string()
            )]
        );
        let styles: Vec<SpanStyle> = spans.iter().map(|(_, style)| *style).collect();
        assert_eq!(
            styles,
            vec![
                SpanStyle::Bold,
                SpanStyle::Code,
                SpanStyle::Italic,
                SpanStyle::Link
            ]
        );
        // Ranges point at the plain text, not the source.
        assert_eq!(&plain[spans[0].0.clone()], "bold");
    }

    #[test]
    fn underscores_are_left_alone() {
        let (plain, spans, _) = inline("COBDECK_STATE_DIR and __init__");
        assert_eq!(plain, "COBDECK_STATE_DIR and __init__");
        assert!(spans.is_empty());
    }

    #[test]
    fn lone_pipe_line_terminates_parsing() {
        // A `|` row without a separator line used to break out of the
        // paragraph loop without advancing, freezing the UI thread forever.
        let blocks = parse("| not a table\nplain\n");
        assert_eq!(paragraph_text(&blocks[0]), "| not a table");
        assert_eq!(paragraph_text(&blocks[1]), "plain");

        let blocks = parse("text\n| dangling\n");
        assert_eq!(paragraph_text(&blocks[0]), "text");
        assert_eq!(paragraph_text(&blocks[1]), "| dangling");
    }

    #[test]
    fn images_become_alt_text() {
        let (plain, spans, _) = inline("![overview](docs/overview.png)");
        assert_eq!(plain, "overview");
        assert_eq!(spans, vec![(0..8, SpanStyle::Image)]);
    }

    #[test]
    fn the_preview_parses_once_per_version() {
        let cache = PreviewCache::default();
        let source = "# Title\n\nbody";
        let first = cache.blocks(1, 0, source).unwrap();
        let again = cache.blocks(1, 0, source).unwrap();
        assert!(
            Rc::ptr_eq(&first, &again),
            "same version must reuse the parse"
        );

        let edited = cache.blocks(1, 1, source).unwrap();
        assert!(!Rc::ptr_eq(&first, &edited), "a new version must re-parse");

        // Tabs are keyed by id: a second file that happens to share the
        // version and length must not reuse the first one's blocks.
        let other = cache.blocks(2, 0, source).unwrap();
        assert!(!Rc::ptr_eq(&first, &other));
    }

    #[test]
    fn an_oversized_document_is_never_parsed() {
        let cache = PreviewCache::default();
        let huge = "a".repeat(MAX_PREVIEW_BYTES + 1);
        assert!(cache.blocks(1, 0, &huge).is_none());
        assert!(cache.blocks(1, 1, "small").is_some());
    }
}
