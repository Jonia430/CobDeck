//! Markdown preview bridge for gpui-kit's `TextView`.
//!
//! `TextView` (from `gpui-base`) parses the document, lays out headings,
//! lists, quotes and tables, virtualizes long documents and owns selection.
//! What stays here is the bridge:
//!
//! 1. the size cap — previewing a huge file would stall the frame;
//! 2. image resolution — local files must canonicalize inside the workspace;
//!    remote images are kept only after the editor has prefetched them into
//!    local temp files. HTTP and data URLs become alt text, so the preview
//!    never makes a network request.
//!
//! Fenced and inline code are left byte-for-byte untouched so a code sample
//! that happens to contain `![...]` is not rewritten.

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use gpui_kit::{ImageFormat, ImageSource, SharedUri};

/// Previewing a huge document would stall the frame; the editor itself reads
/// far larger files, so this cap is specific to the rendered preview.
pub const MAX_PREVIEW_BYTES: usize = 512 * 1024;

/// A single image larger than this stays alt text: decoding it would stall
/// the preview for no benefit.
pub const MAX_PREVIEW_IMAGE_BYTES: u64 = 32 * 1024 * 1024;

/// Zero-based source-line span of one top-level Markdown block.
///
/// The rendered preview virtualizes its top-level blocks in source order.
/// Keeping the same numbering here lets the editor and preview translate a
/// vertical scroll position through the document itself instead of through
/// unrelated pixel heights.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BlockLineSpan {
    pub start_line: usize,
    pub end_line: usize,
}

/// Top-level block line spans in the order the preview's list renders them.
///
/// This mirrors the default parser configuration used by gpui-base's
/// `TextView`: GFM plus math constructs, with frontmatter disabled. The parser
/// has historically panicked on a few malformed inputs, so it is isolated the
/// same way the view isolates it; a failed parse behaves like one plain-text
/// block.
pub fn block_line_spans(source: &str) -> Vec<BlockLineSpan> {
    let mut options = markdown::ParseOptions::gfm();
    options.constructs.frontmatter = false;
    options.constructs.math_text = true;
    options.constructs.math_flow = true;

    let parsed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        markdown::to_mdast(source, &options)
    }))
    .ok()
    .and_then(Result::ok);

    let Some(markdown::mdast::Node::Root(root)) = parsed else {
        return vec![BlockLineSpan {
            start_line: 0,
            end_line: source.split('\n').count().saturating_sub(1),
        }];
    };

    let mut next_line = 0;
    root.children
        .iter()
        .map(|node| {
            let span = node
                .position()
                .map(|position| {
                    let start = position.start.offset.min(source.len());
                    let end = position.end.offset.min(source.len());
                    let start_line = line_index_at_offset(source, start);
                    let end_line = if end > start {
                        line_index_at_offset(source, end - 1)
                    } else {
                        start_line
                    };
                    BlockLineSpan {
                        start_line,
                        end_line: end_line.max(start_line),
                    }
                })
                .unwrap_or(BlockLineSpan {
                    start_line: next_line,
                    end_line: next_line,
                });
            next_line = span.end_line.saturating_add(1);
            span
        })
        .collect()
}

/// Byte range covering whole source lines `start_line..=end_line`.
pub fn block_byte_range(source: &str, span: BlockLineSpan) -> Range<usize> {
    let start = line_byte_range(source, span.start_line).start;
    let end = line_byte_range(source, span.end_line).end;
    start..end.max(start)
}

fn line_index_at_offset(source: &str, offset: usize) -> usize {
    source.as_bytes()[..offset.min(source.len())]
        .iter()
        .filter(|byte| **byte == b'\n')
        .count()
}

fn line_byte_range(source: &str, line: usize) -> Range<usize> {
    let mut start = 0;
    for (index, segment) in source.split_inclusive('\n').enumerate() {
        let end = start + segment.len();
        if index == line {
            return start..end;
        }
        start = end;
    }
    source.len()..source.len()
}

/// Where a document's relative image URLs resolve from.
///
/// Local documents use `base_dir` + `root`. Remote documents have no local
/// canonical root, so the editor prefetches them over Server RPC and passes the
/// resulting URL-to-temp-file map through `remote_images`.
#[derive(Clone, Copy, Default)]
pub struct ImageBases<'a> {
    pub base_dir: Option<&'a Path>,
    pub root: Option<&'a Path>,
    pub remote_images: Option<&'a HashMap<String, PathBuf>>,
}

/// One relative image reference in a remote Markdown document.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteImageTarget {
    /// URL exactly as written in the Markdown source.
    pub url: String,
    /// Workspace-relative POSIX path addressed through the remote backend.
    pub path: String,
}

/// Relative image URLs outside fenced and inline code that a remote editor can
/// safely fetch through its workspace-rooted Server RPC backend.
pub fn remote_image_targets(document_path: &str, markdown: &str) -> Vec<RemoteImageTarget> {
    let mut targets = Vec::new();
    let mut seen = HashSet::new();
    let mut fence: Option<&str> = None;
    for line in markdown.split_inclusive('\n') {
        let body = line.strip_suffix('\n').unwrap_or(line);
        let trimmed = body.trim_start();
        if let Some(marker) = fence {
            if trimmed.starts_with(marker) {
                fence = None;
            }
            continue;
        }
        if let Some(marker) = fence_marker(trimmed) {
            fence = Some(marker);
            continue;
        }

        let mut index = 0;
        let mut in_code = false;
        while index < body.len() {
            let rest = &body[index..];
            if rest.starts_with('`') {
                let run = rest.chars().take_while(|ch| *ch == '`').count();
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
                if let Some(path) = remote_image_path(document_path, image.url)
                    && seen.insert(image.url.to_string())
                {
                    targets.push(RemoteImageTarget {
                        url: image.url.to_string(),
                        path,
                    });
                }
                index += image.consumed;
                continue;
            }
            let ch = rest.chars().next().unwrap_or_default();
            index += ch.len_utf8();
        }
    }
    targets
}

/// Rewrite unsupported images to their alt text and collect the local ones.
///
/// The returned map is keyed by the URL exactly as it appears in the source,
/// which is what `TextView`'s image resolver receives.
pub fn rewrite_images(markdown: &str, bases: ImageBases<'_>) -> (String, HashMap<String, PathBuf>) {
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

/// A 1x1 transparent PNG for an image node the rewrite did not recognize (a
/// reference-style or HTML image). It must not fall through to
/// `ImageSource`'s URI path, which would make GPUI fetch a remote image.
pub fn transparent_image() -> ImageSource {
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
    ImageSource::Image(Arc::new(gpui_kit::Image::from_bytes(
        ImageFormat::Png,
        PNG.to_vec(),
    )))
}

/// The resolver handed to `TextView::image_source`.
pub fn resolver(
    images: Arc<HashMap<String, PathBuf>>,
) -> impl Fn(&SharedUri) -> ImageSource + Send + Sync + 'static {
    move |uri| match images.get(uri.as_str()) {
        Some(path) => ImageSource::from(path.as_path()),
        None => transparent_image(),
    }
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
            match local_image_path(bases, image.url).or_else(|| {
                bases
                    .remote_images
                    .and_then(|images| images.get(image.url).cloned())
            }) {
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

// Keep POSIX separators even when the desktop runs on Windows.
fn remote_relative_path(path: &str) -> Option<String> {
    if path.starts_with('/') || path.chars().any(char::is_control) {
        return None;
    }
    let mut parts = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => continue,
            ".." => return None,
            _ => parts.push(part),
        }
    }
    Some(parts.join("/"))
}

/// Workspace-relative POSIX path for a remote Markdown image URL.
fn remote_image_path(document_path: &str, url: &str) -> Option<String> {
    let url = url.trim();
    if url.is_empty()
        || url.starts_with('/')
        || url.starts_with('#')
        || url.starts_with("data:")
        || url.contains("://")
    {
        return None;
    }
    if !is_image_extension(Path::new(url).extension().and_then(|ext| ext.to_str())) {
        return None;
    }
    let document = remote_relative_path(document_path)?;
    let parent = document
        .rsplit_once('/')
        .map(|(parent, _)| parent)
        .unwrap_or("");
    let joined = if parent.is_empty() {
        url.to_string()
    } else {
        format!("{parent}/{url}")
    };
    remote_relative_path(&joined)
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

#[cfg(test)]
mod tests {
    use super::*;

    fn alt_text(markdown: &str) -> String {
        rewrite_images(markdown, ImageBases::default()).0
    }

    fn temp_workspace(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "cobdeck-markdown-{}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            name
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp workspace");
        dir
    }

    #[test]
    fn remote_and_absolute_images_become_alt_text() {
        let source = "![remote](https://example.com/a.png) ![abs](/etc/a.png) ![up](../a.png)";
        let text = alt_text(source);
        assert_eq!(text, "remote abs up");
    }

    #[test]
    fn a_local_image_inside_the_workspace_is_kept() {
        let dir = temp_workspace("inside");
        std::fs::create_dir_all(dir.join("img")).unwrap();
        std::fs::write(dir.join("img/a.png"), b"png").unwrap();
        let markdown = "![pic](img/a.png)";
        let (text, images) = rewrite_images(
            markdown,
            ImageBases {
                base_dir: Some(&dir),
                root: Some(&dir),
                remote_images: None,
            },
        );
        assert_eq!(text, markdown);
        let resolved = images.get("img/a.png").expect("image kept");
        assert!(resolved.starts_with(dir.canonicalize().unwrap()));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_symlink_escaping_the_workspace_becomes_alt_text() {
        let dir = temp_workspace("symlink");
        let outside = temp_workspace("outside");
        std::fs::write(outside.join("a.png"), b"png").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(outside.join("a.png"), dir.join("a.png")).unwrap();
        #[cfg(not(unix))]
        std::fs::write(dir.join("a.png"), b"png").unwrap();
        let (text, images) = rewrite_images(
            "![pic](a.png)",
            ImageBases {
                base_dir: Some(&dir),
                root: Some(&dir),
                remote_images: None,
            },
        );
        if cfg!(unix) {
            assert_eq!(text, "pic");
            assert!(images.is_empty());
        }
        let _ = std::fs::remove_dir_all(dir);
        let _ = std::fs::remove_dir_all(outside);
    }

    #[test]
    fn fenced_and_inline_code_keep_image_syntax() {
        let source = "```\n![x](http://e/x.png)\n```\n`![y](http://e/y.png)`\n";
        let text = alt_text(source);
        assert_eq!(text, source);
    }

    #[test]
    fn https_url_without_a_scheme_separator_is_rejected() {
        assert_eq!(alt_text("![x](mailto:a@b)"), "x");
    }

    #[test]
    fn remote_image_targets_resolve_relative_to_the_document() {
        let source = "\
![root](docs/overview.png)
![again](docs/overview.png)
![nested](./pic.png)
![remote](https://example.com/a.png)
![abs](/etc/a.png)
![up](../a.png)
![text](notes.txt)
```
![fenced](docs/code.png)
```
`![inline](docs/inline.png)`
";
        assert_eq!(
            remote_image_targets("README.md", source),
            vec![
                RemoteImageTarget {
                    url: "docs/overview.png".to_string(),
                    path: "docs/overview.png".to_string(),
                },
                RemoteImageTarget {
                    url: "./pic.png".to_string(),
                    path: "pic.png".to_string(),
                },
            ]
        );
        assert_eq!(
            remote_image_targets("docs/guide.md", "![pic](img/a.png)"),
            vec![RemoteImageTarget {
                url: "img/a.png".to_string(),
                path: "docs/img/a.png".to_string(),
            }]
        );
    }

    #[test]
    fn prefetched_remote_images_are_kept_in_the_preview() {
        let cached = PathBuf::from("cached-overview.png");
        let remote_images = HashMap::from([("docs/overview.png".to_string(), cached.clone())]);
        let markdown = "![CobDeck 界面概览](docs/overview.png)";
        let (text, images) = rewrite_images(
            markdown,
            ImageBases {
                remote_images: Some(&remote_images),
                ..ImageBases::default()
            },
        );
        assert_eq!(text, markdown);
        assert_eq!(images.get("docs/overview.png"), Some(&cached));
    }

    #[test]
    fn top_level_blocks_keep_their_source_line_spans() {
        let source = "# Title\n\nfirst line\nsecond line\n\n```rust\nfn x() {}\n```\n";
        assert_eq!(
            block_line_spans(source),
            vec![
                BlockLineSpan {
                    start_line: 0,
                    end_line: 0,
                },
                BlockLineSpan {
                    start_line: 2,
                    end_line: 3,
                },
                BlockLineSpan {
                    start_line: 5,
                    end_line: 7,
                },
            ]
        );
    }

    #[test]
    fn block_byte_range_covers_all_source_lines_in_the_block() {
        let source = "# Title\n\nfirst\nsecond\n";
        let span = BlockLineSpan {
            start_line: 2,
            end_line: 3,
        };
        assert_eq!(&source[block_byte_range(source, span)], "first\nsecond\n");
    }
}
