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
    AnyElement, FontStyle, FontWeight, HighlightStyle, Hsla, InteractiveText, SharedString,
    StyledText, UnderlineStyle, div, px, rgb,
};

use cob_theme::SyntaxToken;

use crate::syntax::{Lang, scan_line};

/// Previewing a huge file would stall the frame; the text editor truncates at
/// 5 MB, this keeps the renderer well below that.
const MAX_PREVIEW_BYTES: usize = 512 * 1024;

/// Outer inset of the preview, in logical pixels. It is applied by each list
/// item (top item gets the top inset, the last one the bottom inset) because a
/// virtualized list measures items in isolation.
pub const PREVIEW_PADDING: f32 = 16.0;

/// Space between two consecutive top-level blocks.
pub const PREVIEW_GAP: f32 = 12.0;

/// One block of a Markdown document.
///
/// Every text run in a block carries its already-parsed inline form
/// ([`Inline`]) or its code tokens ([`CodeLine`]), so drawing a block never
/// looks at its source again: the document is parsed once per edit and the
/// result is shared through [`PreviewCache`].
#[derive(Debug, PartialEq)]
pub enum Block {
    Heading {
        level: usize,
        text: Inline,
    },
    Paragraph(Inline),
    Quote(Vec<Inline>),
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
        lines: Vec<CodeLine>,
    },
    Rule,
    Table {
        header: Vec<Inline>,
        rows: Vec<Vec<Inline>>,
    },
}

#[derive(Debug, PartialEq)]
pub struct ListItem {
    pub depth: usize,
    pub text: Inline,
}

/// A text run with its inline markup already resolved.
///
/// `plain` is the visible text; `spans` and `links` are byte ranges into it.
/// The text is a [`SharedString`] so painting it is a refcount bump instead of
/// a copy of the document.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Inline {
    pub plain: SharedString,
    pub spans: Vec<(Range<usize>, SpanStyle)>,
    pub links: Vec<(Range<usize>, SharedString)>,
}

/// One line of a fenced code block: the source line and the token classes the
/// scanner found in it. Colours are resolved from the theme while painting, so
/// a cached line still follows a theme change.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CodeLine {
    pub text: SharedString,
    pub spans: Vec<(Range<usize>, SyntaxToken)>,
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
///
/// The cached blocks are fully prepared: inline emphasis, link targets and
/// code tokens were resolved by [`parse`], so a frame only maps them onto the
/// theme's colours.
#[derive(Default)]
pub struct PreviewCache {
    cached: std::cell::RefCell<Option<CachedPreview>>,
}

#[derive(Clone)]
struct CachedPreview {
    key: PreviewKey,
    blocks: Rc<Vec<Block>>,
    /// Each block's first link-hitbox id; see [`link_offsets`].
    link_offsets: Rc<Vec<usize>>,
}

/// Identity of a parsed document: the tab it belongs to, its edit version and
/// its byte length. File paths repeat across tabs, so the id is part of the
/// key; the length catches a reload that kept the version.
type PreviewKey = (u64, u64, usize);

impl PreviewCache {
    fn load(&self, id: u64, version: u64, markdown: &str) -> Option<CachedPreview> {
        if markdown.len() > MAX_PREVIEW_BYTES {
            return None;
        }
        let key = (id, version, markdown.len());
        {
            let cached = self.cached.borrow();
            if let Some(cached) = cached.as_ref()
                && cached.key == key
            {
                return Some(cached.clone());
            }
        }
        let blocks = Rc::new(parse(markdown));
        let cached = CachedPreview {
            key,
            link_offsets: Rc::new(link_offsets(&blocks)),
            blocks,
        };
        *self.cached.borrow_mut() = Some(cached.clone());
        Some(cached)
    }

    /// Parsed document, or `None` when the file is too large to preview.
    /// Only the tests need the blocks without the link offsets.
    #[cfg(test)]
    pub fn blocks(&self, id: u64, version: u64, markdown: &str) -> Option<Rc<Vec<Block>>> {
        self.load(id, version, markdown).map(|cached| cached.blocks)
    }

    /// Everything the virtualized preview builds from: the parsed blocks and
    /// the per-block link-id prefix sums. Both are derived once per document,
    /// not once per frame.
    pub fn render_data(
        &self,
        id: u64,
        version: u64,
        markdown: &str,
    ) -> Option<(Rc<Vec<Block>>, Rc<Vec<usize>>)> {
        self.load(id, version, markdown)
            .map(|cached| (cached.blocks, cached.link_offsets))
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

/// Prefix offset of each block's first link hitbox id.
///
/// Link ids must be independent of which blocks are painted: a virtualized
/// preview builds only the visible blocks, and a per-frame counter that only
/// advanced for painted links would make two blocks share an id (sending a
/// click to the wrong URL). A prefix sum over the whole document fixes each
/// block's first slot forever.
pub fn link_offsets(blocks: &[Block]) -> Vec<usize> {
    let mut offsets = Vec::with_capacity(blocks.len());
    let mut next = 0usize;
    for block in blocks {
        offsets.push(next);
        next += link_slots(block);
    }
    offsets
}

/// How many interactive link hitboxes a block owns. A text run without links
/// still reserves its slot, so the numbering stays a simple prefix sum.
fn link_slots(block: &Block) -> usize {
    match block {
        Block::Heading { .. } | Block::Paragraph(_) => 1,
        Block::Quote(lines) => lines.len(),
        Block::List { items, .. } => items.len(),
        Block::Table { header, rows } => (rows.len() + 1) * table_columns(header.len(), rows),
        Block::Code { .. } | Block::Rule => 0,
    }
}

pub fn render_block(
    theme: &crate::theme::ThemeSnapshot,
    block: &Block,
    link_id: usize,
    code_font: &SharedString,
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
        Block::Code { lines, .. } => code(theme, lines, code_font),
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
    text: &Inline,
    link_id: usize,
) -> AnyElement {
    let (size, weight) = match level {
        1 => (26.0, FontWeight::BOLD),
        2 => (21.0, FontWeight::BOLD),
        3 => (18.0, FontWeight::SEMIBOLD),
        4 => (16.0, FontWeight::SEMIBOLD),
        _ => (14.0, FontWeight::SEMIBOLD),
    };
    div()
        .text_size(crate::ui::ui_size(size))
        .font_weight(weight)
        .text_color(rgba(theme.text))
        .when(level <= 2, |this| {
            this.pb_1()
                .border_b_1()
                .border_color(rgba(theme.border_soft))
        })
        .child(styled(theme, text, link_id))
        .into_any_element()
}

fn paragraph(theme: &crate::theme::ThemeSnapshot, text: &Inline, link_id: usize) -> AnyElement {
    div()
        .text_sm()
        .text_color(rgba(theme.text))
        .child(styled(theme, text, link_id))
        .into_any_element()
}

fn quote(theme: &crate::theme::ThemeSnapshot, lines: &[Inline], link_id: usize) -> AnyElement {
    let mut children = Vec::with_capacity(lines.len());
    for (offset, line) in lines.iter().enumerate() {
        children.push(
            div()
                .text_sm()
                .text_color(rgba(theme.text_secondary))
                .child(styled(theme, line, link_id + offset))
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
    link_id: usize,
) -> AnyElement {
    let mut children = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        let marker = if ordered {
            format!("{}.", start + index)
        } else {
            "•".to_string()
        };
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
                        .child(styled(theme, &item.text, link_id + index)),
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

fn code(
    theme: &crate::theme::ThemeSnapshot,
    lines: &[CodeLine],
    font_family: &SharedString,
) -> AnyElement {
    let mut children = Vec::with_capacity(lines.len());
    for line in lines {
        children.push(code_line(theme, line));
    }
    div()
        .p_2()
        .rounded(px(theme.metrics().radius_md))
        .bg(rgba(theme.panel))
        .border_1()
        .border_color(rgba(theme.border_soft))
        .font(crate::fonts::code_font(font_family.clone()))
        .flex()
        .flex_col()
        .children(children)
        .into_any_element()
}

/// One line of a fenced block, coloured with the theme's `[syntax]` tokens
/// when the fence named a language the scanner knows. An unknown or missing
/// language renders in the plain code colour, which is also what a line full
/// of prose will look like.
fn code_line(theme: &crate::theme::ThemeSnapshot, line: &CodeLine) -> AnyElement {
    // An empty line still needs a glyph to get a row of line height; it never
    // carries token ranges, so the substituted text cannot break them.
    let text = if line.text.is_empty() {
        SharedString::new_static(" ")
    } else {
        line.text.clone()
    };
    let mut text = StyledText::new(text);
    if !line.spans.is_empty() {
        let syntax = theme.syntax();
        text = text.with_highlights(line.spans.iter().map(|(range, token)| {
            (
                range.clone(),
                HighlightStyle {
                    color: Some(rgba(syntax.get(*token))),
                    ..Default::default()
                },
            )
        }));
    }
    div()
        .text_xs()
        .text_color(rgba(theme.text_secondary))
        .child(text)
        .into_any_element()
}

/// GFM lets a row carry more cells than the separator declared; render the
/// widest row instead of silently dropping the extra cells.
fn table_columns(header_len: usize, rows: &[Vec<Inline>]) -> usize {
    rows.iter()
        .map(Vec::len)
        .max()
        .unwrap_or(0)
        .max(header_len)
        .max(1)
}

fn table(
    theme: &crate::theme::ThemeSnapshot,
    header: &[Inline],
    rows: &[Vec<Inline>],
    link_id: usize,
) -> AnyElement {
    let columns = table_columns(header.len(), rows);
    let mut children = Vec::new();
    let mut head = div().flex().bg(rgba(theme.panel));
    for index in 0..columns {
        head = head.child(table_cell(
            theme,
            header.get(index).unwrap_or_else(|| empty_inline()),
            true,
            link_id + index,
        ));
    }
    children.push(head.into_any_element());
    for (row_index, row) in rows.iter().enumerate() {
        let mut cells = div()
            .flex()
            .border_t_1()
            .border_color(rgba(theme.border_soft));
        for index in 0..columns {
            cells = cells.child(table_cell(
                theme,
                row.get(index).unwrap_or_else(|| empty_inline()),
                false,
                link_id + (row_index + 1) * columns + index,
            ));
        }
        children.push(cells.into_any_element());
    }
    div()
        .flex()
        .flex_col()
        .border_1()
        .border_color(rgba(theme.border_soft))
        .rounded(px(theme.metrics().radius_md))
        .overflow_hidden()
        .children(children)
        .into_any_element()
}

/// The run a ragged table row leaves empty. One shared instance keeps the
/// per-frame cost of a missing cell at a pointer, not an allocation.
fn empty_inline() -> &'static Inline {
    static EMPTY: std::sync::OnceLock<Inline> = std::sync::OnceLock::new();
    EMPTY.get_or_init(Inline::default)
}

fn table_cell(
    theme: &crate::theme::ThemeSnapshot,
    text: &Inline,
    header: bool,
    link_id: usize,
) -> AnyElement {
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
        .child(styled(theme, text, link_id))
        .into_any_element()
}

/// Build the styled text element for a block. The element's own text style
/// (size, colour) is inherited, only the spans override parts of it.
///
/// When the text contains links the result is an [`InteractiveText`] whose
/// link ranges open in the system browser; `link_id` keeps those hitboxes
/// stable across frames.
fn styled(theme: &crate::theme::ThemeSnapshot, text: &Inline, link_id: usize) -> AnyElement {
    let mut styled = StyledText::new(text.plain.clone());
    if !text.spans.is_empty() {
        styled = styled.with_highlights(
            text.spans
                .iter()
                .map(|(range, style)| (range.clone(), highlight(theme, *style))),
        );
    }
    if text.links.is_empty() {
        return styled.into_any_element();
    }
    let ranges: Vec<Range<usize>> = text.links.iter().map(|(range, _)| range.clone()).collect();
    let urls: Vec<SharedString> = text.links.iter().map(|(_, url)| url.clone()).collect();
    InteractiveText::new(("markdown-link", link_id), styled)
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
///
/// This is the only place that reads the source: block structure, inline
/// emphasis and code tokens are all resolved here, so painting a cached
/// document is pure element construction.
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
                let line = lines[index];
                code.push(CodeLine {
                    text: SharedString::new(line),
                    spans: lang.map(|lang| scan_line(line, lang)).unwrap_or_default(),
                });
                index += 1;
            }
            index += 1; // closing fence (or end of file)
            blocks.push(Block::Code { lang, lines: code });
            continue;
        }
        if let Some((level, text)) = atx_heading(trimmed) {
            blocks.push(Block::Heading {
                level,
                text: inline(text),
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
                quote.push(inline(rest.trim_start()));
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
                        text: inline(item.text),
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
            let header = table_cells(trimmed).into_iter().map(inline).collect();
            index += 2;
            let mut rows = Vec::new();
            while index < lines.len() && lines[index].trim().starts_with('|') {
                rows.push(
                    table_cells(lines[index].trim())
                        .into_iter()
                        .map(inline)
                        .collect(),
                );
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
            paragraph.push(line);
            index += 1;
        }
        if paragraph.is_empty() {
            // The line starts a block we could not parse (a lone `|` row that
            // is not a table is the common case). Consume it as text so the
            // outer loop always makes progress instead of spinning forever.
            paragraph.push(lines[index].trim());
            index += 1;
        }
        blocks.push(Block::Paragraph(inline(&paragraph.join(" "))));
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

struct ParsedItem<'a> {
    ordered: bool,
    /// The number written in the source; bullets carry 1.
    number: usize,
    depth: usize,
    /// The item text as written, inline markup still in it.
    text: &'a str,
}

fn list_item(line: &str) -> Option<ParsedItem<'_>> {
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
        text: rest.trim(),
    })
}

fn is_table_separator(line: &str) -> bool {
    if !line.starts_with('|') {
        return false;
    }
    let cells = table_cells(line);
    !cells.is_empty()
        && cells.iter().copied().all(|cell| {
            let cell = cell.strip_prefix(':').unwrap_or(cell);
            let cell = cell.strip_suffix(':').unwrap_or(cell);
            !cell.is_empty() && cell.chars().all(|ch| ch == '-')
        })
}

fn table_cells(line: &str) -> Vec<&str> {
    line.trim()
        .trim_start_matches('|')
        .trim_end_matches('|')
        .split('|')
        .map(str::trim)
        .collect()
}

/// Strip inline markup and return the visible text with the emphasis spans and
/// the clickable link ranges that describe it.
///
/// Only `*` emphasis is understood: `_` is too common inside identifiers
/// (`COBDECK_STATE_DIR`) to treat as markup.
///
/// Every lookahead is memoised, so a document full of stray markers (a run of
/// `[` with no `]`, a link whose URL is never closed) costs one scan per
/// delimiter rather than one scan per marker. Without that, the fallback for an
/// unclosed marker rescanned the whole remainder each time it was hit.
pub fn inline(source: &str) -> Inline {
    let mut plain = String::with_capacity(source.len());
    let mut spans: Vec<(Range<usize>, SpanStyle)> = Vec::new();
    let mut links: Vec<(Range<usize>, SharedString)> = Vec::new();
    let mut index = 0;
    // A miss is permanent: once `find` fails, no later position can match the
    // delimiter either, so each one is searched at most once past its last
    // occurrence.
    let mut bold_lost = false;
    let mut italic_lost = false;
    let mut code_lost = false;
    let mut url_lost = false;
    // `]` may exist but stay unusable (no `(` follows it), so it needs a
    // cursor instead of a flag.
    let mut brackets = DelimiterCursor::default();
    while index < source.len() {
        let rest = &source[index..];
        let marker = if rest.starts_with("**") {
            Some(("**", SpanStyle::Bold, &mut bold_lost))
        } else if rest.starts_with('`') {
            Some(("`", SpanStyle::Code, &mut code_lost))
        } else if rest.starts_with('*') {
            Some(("*", SpanStyle::Italic, &mut italic_lost))
        } else {
            None
        };
        if let Some((marker, style, lost)) = marker {
            let after = index + marker.len();
            if let Some(close) = find_delimiter(source, after, marker, lost) {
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
        if rest.starts_with("![")
            && let Some((label_end, url_end)) =
                link_target(source, index, &mut brackets, &mut url_lost)
        {
            let start = plain.len();
            plain.push_str(&source[index + 2..label_end]);
            spans.push((start..plain.len(), SpanStyle::Image));
            index = label_end + url_end + 3;
            continue;
        }
        if rest.starts_with('[')
            && let Some((label_end, url_end)) =
                link_target(source, index, &mut brackets, &mut url_lost)
        {
            let start = plain.len();
            plain.push_str(&source[index + 1..label_end]);
            spans.push((start..plain.len(), SpanStyle::Link));
            links.push((
                start..plain.len(),
                SharedString::new(&source[label_end + 2..label_end + 2 + url_end]),
            ));
            index = label_end + url_end + 3;
            continue;
        }
        let ch = rest.chars().next().unwrap_or_default();
        plain.push(ch);
        index += ch.len_utf8();
    }
    Inline {
        plain: SharedString::new(plain),
        spans,
        links,
    }
}

/// `source[from..].find(needle)`, remembering that a miss is permanent: the
/// needle is then absent from every later position too.
fn find_delimiter(source: &str, from: usize, needle: &str, lost: &mut bool) -> Option<usize> {
    if *lost {
        return None;
    }
    let found = source[from..].find(needle);
    if found.is_none() {
        *lost = true;
    }
    found
}

/// Label end and closing-parenthesis offset of the `[label](url)` that starts at
/// `index`, when this bracket really opens one.
///
/// Both offsets are absolute: the label ends at `label_end` and the `)` sits
/// `url_end` bytes into `source[label_end + 2..]`.
fn link_target(
    source: &str,
    index: usize,
    brackets: &mut DelimiterCursor,
    url_lost: &mut bool,
) -> Option<(usize, usize)> {
    let label_end = brackets.at_or_after(source, index, ']')?;
    source[label_end + 1..].strip_prefix('(')?;
    let url_end = find_delimiter(source, label_end + 2, ")", url_lost)?;
    Some((label_end, url_end))
}

/// Lookahead over the next occurrence of one delimiter character.
///
/// `index` only grows while scanning, so a query for a position at or before
/// the remembered one is free, and the rescans below never overlap: the whole
/// walk stays linear even for text made of bare `[`.
#[derive(Default)]
struct DelimiterCursor {
    /// `None` until the first query, then the next occurrence at or after the
    /// position of that query (itself possibly `None`).
    next: Option<Option<usize>>,
}

impl DelimiterCursor {
    fn at_or_after(&mut self, source: &str, from: usize, needle: char) -> Option<usize> {
        if let Some(Some(at)) = self.next
            && at >= from
        {
            return Some(at);
        }
        let next = source[from..].find(needle).map(|offset| from + offset);
        self.next = Some(next);
        next
    }
}

fn rgba(hex: u32) -> Hsla {
    Hsla::from(rgb(hex))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Visible text of a run. The block tests care about block structure and
    /// what a reader sees; emphasis and links have their own tests.
    fn plain(text: &Inline) -> &str {
        &text.plain
    }

    fn paragraph_text(block: &Block) -> &str {
        match block {
            Block::Paragraph(text) => plain(text),
            other => panic!("expected a paragraph, got {other:?}"),
        }
    }

    fn heading_parts(block: &Block) -> (usize, &str) {
        match block {
            Block::Heading { level, text } => (*level, plain(text)),
            other => panic!("expected a heading, got {other:?}"),
        }
    }

    /// `(ordered, start, [(depth, text)])` of a list block.
    fn list_parts(block: &Block) -> (bool, usize, Vec<(usize, String)>) {
        match block {
            Block::List {
                ordered,
                start,
                items,
            } => (
                *ordered,
                *start,
                items
                    .iter()
                    .map(|item| (item.depth, plain(&item.text).to_string()))
                    .collect(),
            ),
            other => panic!("expected a list, got {other:?}"),
        }
    }

    #[test]
    fn headings_get_their_level() {
        let blocks = parse("# One\n\n### Three ###\n");
        assert_eq!(blocks.len(), 2);
        assert_eq!(heading_parts(&blocks[0]), (1, "One"));
        assert_eq!(heading_parts(&blocks[1]), (3, "Three"));
    }

    #[test]
    fn paragraphs_join_soft_breaks_and_stop_at_blocks() {
        let blocks = parse("first line\nsecond line\n\n- item\n");
        assert_eq!(paragraph_text(&blocks[0]), "first line second line");
        assert_eq!(
            list_parts(&blocks[1]),
            (false, 1, vec![(0, "item".to_string())])
        );
    }

    #[test]
    fn nested_lists_and_ordered_lists_keep_their_depth() {
        let blocks = parse("- one\n  - nested\n- two\n\n1. first\n2. second\n");
        assert_eq!(
            list_parts(&blocks[0]),
            (
                false,
                1,
                vec![
                    (0, "one".to_string()),
                    (1, "nested".to_string()),
                    (0, "two".to_string()),
                ]
            )
        );
        assert_eq!(
            list_parts(&blocks[1]),
            (
                true,
                1,
                vec![(0, "first".to_string()), (0, "second".to_string())]
            )
        );
    }

    #[test]
    fn ordered_lists_keep_their_source_start_and_closing_hashes_are_removed() {
        let blocks = parse("3. three\n4. four\n\n## C#\n\n## Title ##\n");
        assert_eq!(
            list_parts(&blocks[0]),
            (
                true,
                3,
                vec![(0, "three".to_string()), (0, "four".to_string())]
            )
        );
        assert_eq!(heading_parts(&blocks[1]), (2, "C#"));
        assert_eq!(heading_parts(&blocks[2]), (2, "Title"));
    }

    #[test]
    fn table_columns_cover_the_widest_row() {
        let rows = vec![
            vec![inline("1"), inline("2")],
            vec![inline("3"), inline("4"), inline("5")],
        ];
        assert_eq!(table_columns(2, &rows), 3);
        assert_eq!(table_columns(2, &[]), 2);
    }

    #[test]
    fn fenced_code_keeps_its_lines_verbatim() {
        let blocks = parse("```rust\nlet x = 1;\n\n// done\n```\nafter\n");
        let Block::Code { lang, lines } = &blocks[0] else {
            panic!("expected a code block, got {:?}", blocks[0]);
        };
        assert_eq!(*lang, Some(Lang::Rust));
        assert_eq!(
            lines
                .iter()
                .map(|line| line.text.as_str())
                .collect::<Vec<_>>(),
            vec!["let x = 1;", "", "// done"]
        );
        // Tokens are resolved while parsing, not while painting.
        assert!(
            lines[0]
                .spans
                .iter()
                .any(|(_, token)| *token == SyntaxToken::Keyword)
        );
        assert!(lines[1].spans.is_empty(), "an empty line has no tokens");
        assert_eq!(paragraph_text(&blocks[1]), "after");
    }

    #[test]
    fn quotes_rule_and_table_are_recognised() {
        let blocks = parse("> note\n> again\n\n---\n\n| a | b |\n| --- | --- |\n| 1 | 2 |\n");
        let Block::Quote(lines) = &blocks[0] else {
            panic!("expected a quote, got {:?}", blocks[0]);
        };
        assert_eq!(
            lines.iter().map(plain).collect::<Vec<_>>(),
            vec!["note", "again"]
        );
        assert_eq!(blocks[1], Block::Rule);
        let Block::Table { header, rows } = &blocks[2] else {
            panic!("expected a table, got {:?}", blocks[2]);
        };
        assert_eq!(header.iter().map(plain).collect::<Vec<_>>(), vec!["a", "b"]);
        assert_eq!(rows.len(), 1);
        assert_eq!(
            rows[0].iter().map(plain).collect::<Vec<_>>(),
            vec!["1", "2"]
        );
    }

    #[test]
    fn inline_markup_is_stripped_and_recorded() {
        let run = inline("a **bold** and `code` and *it* and [link](https://x.y)");
        assert_eq!(run.plain, "a bold and code and it and link");
        assert_eq!(
            run.links,
            vec![(
                run.plain.find("link").unwrap()..run.plain.len(),
                SharedString::new_static("https://x.y"),
            )]
        );
        let styles: Vec<SpanStyle> = run.spans.iter().map(|(_, style)| *style).collect();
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
        assert_eq!(&run.plain[run.spans[0].0.clone()], "bold");
    }

    #[test]
    fn underscores_are_left_alone() {
        let run = inline("COBDECK_STATE_DIR and __init__");
        assert_eq!(run.plain, "COBDECK_STATE_DIR and __init__");
        assert!(run.spans.is_empty());
    }

    #[test]
    fn stray_markers_stay_literal_text() {
        let run = inline("**not closed and `nor this");
        assert_eq!(run.plain, "**not closed and `nor this");
        assert!(run.spans.is_empty() && run.links.is_empty());

        let run = inline("[not a link](no closing paren");
        assert_eq!(run.plain, "[not a link](no closing paren");
        assert!(run.spans.is_empty() && run.links.is_empty());
    }

    #[test]
    fn a_document_full_of_stray_markers_is_scanned_once() {
        // Text like this used to make the scanner rescore the whole remainder
        // for every marker: quadratic, so a first preview froze the window for
        // minutes. The same input takes milliseconds now, which makes a
        // regression show up as a hung test rather than a slow one.
        for source in [
            "[".repeat(200_000) + "]",
            "[x](".repeat(50_000),
            "![".repeat(100_000),
            "*".repeat(200_000),
            "`".repeat(200_000),
        ] {
            let run = inline(&source);
            assert_eq!(
                run.plain.len(),
                source.len(),
                "every byte of a marker-only document stays literal text"
            );
            assert!(run.spans.is_empty(), "{:.8}… must not form spans", source);
            assert!(run.links.is_empty(), "{:.8}… must not form links", source);
        }
    }

    #[test]
    fn every_text_run_is_parsed_once_with_the_document() {
        // Painting only maps these onto theme colours; an empty span list here
        // would mean the frame had to parse the text again.
        let blocks = parse(concat!(
            "# **bold** heading\n\n",
            "paragraph with `code` and [a link](https://x.y)\n\n",
            "> *quoted*\n\n",
            "- **item**\n\n",
            "| `cell` |\n| --- |\n| **row** |\n",
        ));
        let Block::Heading { text, .. } = &blocks[0] else {
            panic!("expected a heading, got {:?}", blocks[0]);
        };
        assert_eq!(text.spans.len(), 1, "heading emphasis");
        let Block::Paragraph(text) = &blocks[1] else {
            panic!("expected a paragraph, got {:?}", blocks[1]);
        };
        assert_eq!(text.spans.len(), 2, "code span and link");
        assert_eq!(text.links.len(), 1);
        let Block::Quote(lines) = &blocks[2] else {
            panic!("expected a quote, got {:?}", blocks[2]);
        };
        assert_eq!(lines[0].spans.len(), 1, "quote emphasis");
        let Block::List { items, .. } = &blocks[3] else {
            panic!("expected a list, got {:?}", blocks[3]);
        };
        assert_eq!(items[0].text.spans.len(), 1, "list emphasis");
        let Block::Table { header, rows } = &blocks[4] else {
            panic!("expected a table, got {:?}", blocks[4]);
        };
        assert_eq!(header[0].spans.len(), 1, "header cell emphasis");
        assert_eq!(rows[0][0].spans.len(), 1, "body cell emphasis");
    }

    #[test]
    fn link_slots_count_every_hitbox_a_block_owns() {
        // The ids are a prefix sum over these, so a missing slot would let two
        // blocks share an `InteractiveText` id and send clicks to the wrong
        // URL.
        let blocks = parse(concat!(
            "# t\n\npara\n\n> a\n> b\n\n- x\n- y\n\n```\ncode\n```\n\n",
            "| a | b |\n| --- | --- |\n| 1 | 2 |\n| 3 | 4 | 5 |\n",
        ));
        let slots: Vec<usize> = blocks.iter().map(link_slots).collect();
        // Heading, paragraph, one per quote line, one per list item, the fence,
        // then a table: three columns for each of its three cells per row.
        assert_eq!(slots, vec![1, 1, 2, 2, 0, 3 * 3]);
        // The offsets are the prefix sum of the same slots, so every block's
        // first hitbox id is fixed whether or not earlier blocks are painted.
        assert_eq!(link_offsets(&blocks), vec![0, 1, 2, 4, 6, 6]);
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
        let run = inline("![overview](docs/overview.png)");
        assert_eq!(run.plain, "overview");
        assert_eq!(run.spans, vec![(0..8, SpanStyle::Image)]);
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
