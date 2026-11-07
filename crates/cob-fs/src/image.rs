//! Bounded image-header probing.
//!
//! GPUI's asset loader decodes a whole bitmap before the canvas can paint it,
//! and for an animated file it decodes every frame. A compressed file with a
//! huge canvas or a long animation is therefore a decompression bomb: a few
//! hundred kilobytes on disk can expand into gigabytes of RGBA.
//!
//! The probe parses only the header and block structure of the formats the
//! viewer supports; it never decodes pixels. Callers refuse anything except
//! [`ImageProbe::Ok`] instead of handing the file to the loader.
//!
//! Limits:
//!
//! - a file may not exceed [`MAX_BYTES`] on disk (checked before any read);
//! - a canvas may not exceed [`MAX_PIXELS`];
//! - an animation may not exceed [`MAX_FRAMES`] frames or, together with its
//!   canvas, [`MAX_TOTAL_PIXELS`] decoded pixels. The total budget matches the
//!   single-canvas budget, so an animation cannot allocate more RGBA than a
//!   static image at the limit (32 MP × 4 bytes ≈ 128 MB);
//! - frame counts are read from the block structure: GIF image descriptors,
//!   the APNG `acTL` chunk and WebP `ANMF` chunks. No frame data is decoded.
//!
//! Unknown formats (SVG, ICO, AVIF, …) cannot be bounded by header parsing and
//! are allowed up to the byte limit, matching the previous behavior.

use std::fs::File;
use std::io::{BufReader, ErrorKind, Read, Seek, SeekFrom};
use std::path::Path;

use crate::{EntryKind, FsError, LocalFs};

/// Preview files larger than this are refused before any bytes are read.
pub const MAX_BYTES: u64 = 32 * 1024 * 1024;

/// A single canvas larger than this is refused. 32 MP is roughly 128 MB of
/// RGBA, which is the memory a preview may reasonably use.
pub const MAX_PIXELS: u64 = 32_000_000;

/// Hard cap on animation frames, independent of the canvas size.
pub const MAX_FRAMES: u32 = 500;

/// Total decoded pixels across all frames of an animation. Kept equal to
/// [`MAX_PIXELS`] so an animation never exceeds the static memory ceiling.
pub const MAX_TOTAL_PIXELS: u64 = 32_000_000;

const PNG_SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";
const GIF87A: &[u8] = b"GIF87a";
const GIF89A: &[u8] = b"GIF89a";

/// Numeric limits applied by [`probe_bytes`] and [`probe_workspace_file_with_limits`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImageLimits {
    pub max_bytes: u64,
    pub max_pixels: u64,
    pub max_frames: u32,
    pub max_total_pixels: u64,
}

impl Default for ImageLimits {
    fn default() -> Self {
        Self {
            max_bytes: MAX_BYTES,
            max_pixels: MAX_PIXELS,
            max_frames: MAX_FRAMES,
            max_total_pixels: MAX_TOTAL_PIXELS,
        }
    }
}

/// Format recognised by the magic bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageFormat {
    Png,
    Jpeg,
    Gif,
    Bmp,
    Webp,
    /// Not one of the formats the probe understands. The file is bounded by
    /// size only and the canvas size is unknown (`width`/`height` are 0).
    Unknown,
}

/// Canvas and animation metadata from a bounded header parse.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImageInfo {
    pub format: ImageFormat,
    pub width: u32,
    pub height: u32,
    /// Frames the file declares or the block walk counted. `Some(1)` for a
    /// still GIF, `Some(n)` for an animation, `None` for formats that cannot
    /// animate or whose animation metadata is absent.
    pub frames: Option<u32>,
}

/// Why a known format could not be bounded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UnreadableReason {
    /// The workspace path does not exist or could not be resolved.
    NotFound,
    /// The path was rejected by workspace containment (`..`, absolute, …).
    InvalidPath,
    /// The entry is not a regular file.
    NotAFile,
    /// The file could not be opened or read.
    Io(String),
    /// The magic bytes name a supported format, but its header is truncated or
    /// malformed, so the canvas and frame count cannot be bounded.
    Malformed,
}

/// Why an image exceeded a preview limit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TooLargeReason {
    Bytes {
        size: u64,
        limit: u64,
    },
    Pixels {
        width: u32,
        height: u32,
        limit: u64,
    },
    /// The animation exceeded the frame cap or the total decoded-pixel budget.
    Frames {
        frames: u32,
        width: u32,
        height: u32,
        limit: u64,
    },
}

/// Result of probing one image.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImageProbe {
    Ok(ImageInfo),
    Unreadable(UnreadableReason),
    TooLarge(TooLargeReason),
}

/// Probe an in-memory buffer.
///
/// The byte limit is checked against `bytes.len()`, so pass the complete file
/// (as the remote preview path does). A caller that only holds a prefix gets
/// the frame count visible inside that prefix; use
/// [`probe_workspace_file`] to walk a file to its true end.
pub fn probe_bytes(bytes: &[u8], limits: ImageLimits) -> ImageProbe {
    if bytes.len() as u64 > limits.max_bytes {
        return ImageProbe::TooLarge(TooLargeReason::Bytes {
            size: bytes.len() as u64,
            limit: limits.max_bytes,
        });
    }
    let format = detect_format(bytes);
    let mut source = SliceSource { bytes, position: 0 };
    finish(probe_source(&mut source, format, limits))
}

/// Probe a workspace-relative file through [`LocalFs`] containment.
///
/// The path is resolved like any other workspace read: `..`, absolute paths
/// and symlinks that leave the workspace are rejected before the file is
/// opened. The size is checked from metadata before a single byte is read; the
/// header/block walk then seeks over frame data instead of reading it.
pub fn probe_workspace_file(fs: &LocalFs, relative: &str) -> ImageProbe {
    probe_workspace_file_with_limits(fs, relative, ImageLimits::default())
}

/// Probe a workspace-relative path when only the canonical root is known.
///
/// This rebuilds a [`LocalFs`] so the path goes through the same containment
/// (`..`, absolute paths, symlink escape) instead of being opened directly.
pub fn probe_under_root(root: &Path, relative: &str) -> ImageProbe {
    match LocalFs::new(root.to_path_buf()) {
        Ok(fs) => probe_workspace_file(&fs, relative),
        Err(error) => ImageProbe::Unreadable(UnreadableReason::Io(error.to_string())),
    }
}

/// [`probe_workspace_file`] with explicit limits.
pub fn probe_workspace_file_with_limits(
    fs: &LocalFs,
    relative: &str,
    limits: ImageLimits,
) -> ImageProbe {
    let entry = match fs.stat(relative) {
        Ok(entry) => entry,
        Err(FsError::NotFound(_)) => {
            return ImageProbe::Unreadable(UnreadableReason::NotFound);
        }
        Err(FsError::BadPath(_)) => {
            return ImageProbe::Unreadable(UnreadableReason::InvalidPath);
        }
        Err(FsError::IsDirectory(_)) => {
            return ImageProbe::Unreadable(UnreadableReason::NotAFile);
        }
        Err(error) => {
            return ImageProbe::Unreadable(UnreadableReason::Io(error.to_string()));
        }
    };
    if entry.kind == EntryKind::Dir {
        return ImageProbe::Unreadable(UnreadableReason::NotAFile);
    }
    let Some(size) = entry.size else {
        return ImageProbe::Unreadable(UnreadableReason::NotAFile);
    };
    if size > limits.max_bytes {
        return ImageProbe::TooLarge(TooLargeReason::Bytes {
            size,
            limit: limits.max_bytes,
        });
    }
    probe_file(&entry.abs_path, size, limits)
}

fn probe_file(path: &Path, size: u64, limits: ImageLimits) -> ImageProbe {
    let mut file = match File::open(path) {
        Ok(file) => file,
        Err(error) => {
            return ImageProbe::Unreadable(UnreadableReason::Io(error.to_string()));
        }
    };
    let mut prefix = [0u8; 12];
    let read = match read_prefix(&mut file, &mut prefix) {
        Ok(read) => read,
        Err(error) => {
            return ImageProbe::Unreadable(UnreadableReason::Io(error.to_string()));
        }
    };
    let format = detect_format(&prefix[..read]);
    if let Err(error) = file.seek(SeekFrom::Start(0)) {
        return ImageProbe::Unreadable(UnreadableReason::Io(error.to_string()));
    }
    let mut source = FileSource::new(file, size);
    finish(probe_source(&mut source, format, limits))
}

/// Read up to `buffer.len()` bytes, stopping at EOF or on a short read.
fn read_prefix(file: &mut File, buffer: &mut [u8]) -> std::io::Result<usize> {
    let mut read = 0usize;
    while read < buffer.len() {
        match file.read(&mut buffer[read..]) {
            Ok(0) => break,
            Ok(count) => read += count,
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
    }
    Ok(read)
}

fn finish(result: Result<ImageInfo, Failure>) -> ImageProbe {
    match result {
        Ok(info) => ImageProbe::Ok(info),
        Err(Failure::Malformed) => ImageProbe::Unreadable(UnreadableReason::Malformed),
        Err(Failure::Io(message)) => ImageProbe::Unreadable(UnreadableReason::Io(message)),
        Err(Failure::TooLarge(reason)) => ImageProbe::TooLarge(reason),
    }
}

#[derive(Debug)]
enum Failure {
    Malformed,
    Io(String),
    TooLarge(TooLargeReason),
}

/// What the magic bytes name, if anything. Unknown formats are allowed (bounded
/// by file size only); known formats must parse or they are refused.
fn detect_format(bytes: &[u8]) -> ImageFormat {
    if bytes.starts_with(PNG_SIGNATURE) {
        ImageFormat::Png
    } else if bytes.starts_with(GIF87A) || bytes.starts_with(GIF89A) {
        ImageFormat::Gif
    } else if bytes.starts_with(b"BM") {
        ImageFormat::Bmp
    } else if bytes.starts_with(&[0xFF, 0xD8]) {
        ImageFormat::Jpeg
    } else if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        ImageFormat::Webp
    } else {
        ImageFormat::Unknown
    }
}

fn probe_source(
    source: &mut impl Source,
    format: ImageFormat,
    limits: ImageLimits,
) -> Result<ImageInfo, Failure> {
    match format {
        ImageFormat::Png => png_info(source).and_then(|info| validate(info, limits)),
        ImageFormat::Jpeg => jpeg_info(source).and_then(|info| validate(info, limits)),
        ImageFormat::Gif => gif_info(source, limits).and_then(|info| validate(info, limits)),
        ImageFormat::Bmp => bmp_info(source).and_then(|info| validate(info, limits)),
        ImageFormat::Webp => webp_info(source, limits).and_then(|info| validate(info, limits)),
        ImageFormat::Unknown => Ok(ImageInfo {
            format: ImageFormat::Unknown,
            width: 0,
            height: 0,
            frames: None,
        }),
    }
}

fn validate(info: ImageInfo, limits: ImageLimits) -> Result<ImageInfo, Failure> {
    if info.width == 0 || info.height == 0 {
        return Err(Failure::Malformed);
    }
    let pixels = info.width as u64 * info.height as u64;
    if pixels > limits.max_pixels {
        return Err(Failure::TooLarge(TooLargeReason::Pixels {
            width: info.width,
            height: info.height,
            limit: limits.max_pixels,
        }));
    }
    if let Some(frames) = info.frames {
        if frames == 0 {
            return Err(Failure::Malformed);
        }
        let total = (frames as u64).saturating_mul(pixels);
        if frames > limits.max_frames || total > limits.max_total_pixels {
            return Err(Failure::TooLarge(TooLargeReason::Frames {
                frames,
                width: info.width,
                height: info.height,
                limit: limits.max_total_pixels,
            }));
        }
    }
    Ok(info)
}

/// PNG/APNG. `acTL` must precede the first `IDAT`, so walking chunk headers
/// until `IDAT` finds the declared frame count without touching image data.
fn png_info(source: &mut impl Source) -> Result<ImageInfo, Failure> {
    let mut signature = [0u8; 8];
    source.read_exact(&mut signature)?;
    if signature != PNG_SIGNATURE {
        return Err(Failure::Malformed);
    }
    let mut width = 0u32;
    let mut height = 0u32;
    let mut frames = None;
    let mut have_ihdr = false;
    while !source.at_end() {
        let mut header = [0u8; 8];
        source.read_exact(&mut header)?;
        let length = u32::from_be_bytes([header[0], header[1], header[2], header[3]]) as u64;
        match &header[4..8] {
            b"IHDR" => {
                if length < 8 {
                    return Err(Failure::Malformed);
                }
                let mut data = [0u8; 8];
                source.read_exact(&mut data)?;
                width = u32::from_be_bytes([data[0], data[1], data[2], data[3]]);
                height = u32::from_be_bytes([data[4], data[5], data[6], data[7]]);
                have_ihdr = true;
                source.skip(length - 8 + 4)?;
            }
            b"acTL" => {
                if length < 8 {
                    return Err(Failure::Malformed);
                }
                let mut data = [0u8; 8];
                source.read_exact(&mut data)?;
                let count = u32::from_be_bytes([data[0], data[1], data[2], data[3]]);
                if count == 0 {
                    return Err(Failure::Malformed);
                }
                frames = Some(count);
                source.skip(length - 8 + 4)?;
            }
            // The animation control chunk is required before the first image
            // data; nothing later can change the frame count.
            b"IDAT" | b"fdAT" | b"IEND" => break,
            _ => source.skip(length + 4)?,
        }
    }
    if !have_ihdr {
        return Err(Failure::Malformed);
    }
    Ok(ImageInfo {
        format: ImageFormat::Png,
        width,
        height,
        frames,
    })
}

/// GIF. The logical screen is the decode canvas; every image descriptor is one
/// frame. Sub-blocks (image data, graphic control, application extensions) are
/// skipped by their declared length, so no LZW data is read.
fn gif_info(source: &mut impl Source, limits: ImageLimits) -> Result<ImageInfo, Failure> {
    let mut header = [0u8; 13];
    source.read_exact(&mut header)?;
    if &header[0..6] != GIF87A && &header[0..6] != GIF89A {
        return Err(Failure::Malformed);
    }
    let width = u16::from_le_bytes([header[6], header[7]]) as u32;
    let height = u16::from_le_bytes([header[8], header[9]]) as u32;
    if width == 0 || height == 0 {
        return Err(Failure::Malformed);
    }
    let packed = header[10];
    if packed & 0x80 != 0 {
        let entries = 1u64 << ((packed & 0x07) + 1);
        source.skip(entries * 3)?;
    }

    let canvas = width as u64 * height as u64;
    let mut frames = 0u32;
    loop {
        if source.at_end() {
            break;
        }
        let mut introducer = [0u8; 1];
        source.read_exact(&mut introducer)?;
        match introducer[0] {
            0x3B => break,
            // Extension: label byte followed by length-prefixed sub-blocks.
            0x21 => {
                let mut label = [0u8; 1];
                source.read_exact(&mut label)?;
                skip_sub_blocks(source)?;
            }
            // Image descriptor: one frame. The descriptor's width/height are
            // bounded by the logical screen for decoding purposes; the canvas
            // is what the loader allocates per frame.
            0x2C => {
                let mut descriptor = [0u8; 9];
                source.read_exact(&mut descriptor)?;
                let frame_packed = descriptor[8];
                if frame_packed & 0x80 != 0 {
                    let entries = 1u64 << ((frame_packed & 0x07) + 1);
                    source.skip(entries * 3)?;
                }
                let mut code_size = [0u8; 1];
                source.read_exact(&mut code_size)?;
                skip_sub_blocks(source)?;
                frames = frames.saturating_add(1);
                if frames > limits.max_frames
                    || (frames as u64).saturating_mul(canvas) > limits.max_total_pixels
                {
                    return Err(Failure::TooLarge(TooLargeReason::Frames {
                        frames,
                        width,
                        height,
                        limit: limits.max_total_pixels,
                    }));
                }
            }
            // Padding between blocks is legal.
            0x00 => {}
            _ => return Err(Failure::Malformed),
        }
    }
    if frames == 0 {
        return Err(Failure::Malformed);
    }
    Ok(ImageInfo {
        format: ImageFormat::Gif,
        width,
        height,
        frames: Some(frames),
    })
}

/// Skip `[size][data]` blocks until the zero terminator. Reaching the end of
/// the probe window is not malformed: the caller stops walking there.
fn skip_sub_blocks(source: &mut impl Source) -> Result<(), Failure> {
    loop {
        if source.at_end() {
            return Ok(());
        }
        let mut size = [0u8; 1];
        source.read_exact(&mut size)?;
        if size[0] == 0 {
            return Ok(());
        }
        source.skip(size[0] as u64)?;
    }
}

/// JPEG. Scans marker segments for a start-of-frame header. Any number of
/// `0xFF` fill bytes may precede a marker; a stuffed `0x00` is not a marker.
fn jpeg_info(source: &mut impl Source) -> Result<ImageInfo, Failure> {
    let mut soi = [0u8; 2];
    source.read_exact(&mut soi)?;
    if soi != [0xFF, 0xD8] {
        return Err(Failure::Malformed);
    }
    loop {
        let mut byte = [0u8; 1];
        if source.at_end() {
            return Err(Failure::Malformed);
        }
        source.read_exact(&mut byte)?;
        if byte[0] != 0xFF {
            continue;
        }
        // Consume marker fill bytes.
        let marker = loop {
            if source.at_end() {
                return Err(Failure::Malformed);
            }
            source.read_exact(&mut byte)?;
            match byte[0] {
                0xFF => continue,
                0x00 => break 0x00,
                marker => break marker,
            }
        };
        // Standalone markers carry no length field.
        if marker == 0x00 || marker == 0x01 || (0xD0..=0xD7).contains(&marker) {
            continue;
        }
        // End of image or the entropy-coded scan: no frame header was found.
        if marker == 0xD9 || marker == 0xDA {
            return Err(Failure::Malformed);
        }
        let mut length = [0u8; 2];
        source.read_exact(&mut length)?;
        let segment = u16::from_be_bytes(length) as u64;
        if segment < 2 {
            return Err(Failure::Malformed);
        }
        let is_frame = matches!(
            marker,
            0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF
        );
        if is_frame {
            // [precision][height hi/lo][width hi/lo] after the length field.
            let mut frame = [0u8; 5];
            source.read_exact(&mut frame)?;
            let height = u16::from_be_bytes([frame[1], frame[2]]) as u32;
            let width = u16::from_be_bytes([frame[3], frame[4]]) as u32;
            return Ok(ImageInfo {
                format: ImageFormat::Jpeg,
                width,
                height,
                frames: None,
            });
        }
        source.skip(segment - 2)?;
    }
}

/// BMP. Reads the fixed file + info header; a negative height means a top-down
/// bitmap, whose canvas size is the same.
fn bmp_info(source: &mut impl Source) -> Result<ImageInfo, Failure> {
    let mut header = [0u8; 26];
    source.read_exact(&mut header)?;
    if &header[0..2] != b"BM" {
        return Err(Failure::Malformed);
    }
    let header_size = u32::from_le_bytes([header[14], header[15], header[16], header[17]]);
    let (width, height) = if header_size == 12 {
        (
            u16::from_le_bytes([header[18], header[19]]) as u32,
            u16::from_le_bytes([header[20], header[21]]) as u32,
        )
    } else {
        let width = i32::from_le_bytes([header[18], header[19], header[20], header[21]]);
        let height = i32::from_le_bytes([header[22], header[23], header[24], header[25]]);
        if width <= 0 {
            return Err(Failure::Malformed);
        }
        (width as u32, height.unsigned_abs())
    };
    Ok(ImageInfo {
        format: ImageFormat::Bmp,
        width,
        height,
        frames: None,
    })
}

/// WebP. `VP8 `/`VP8L` carry a still image; `VP8X` is the extended container,
/// where `ANMF` chunks are frames. Chunk lengths are used to seek over payloads.
fn webp_info(source: &mut impl Source, limits: ImageLimits) -> Result<ImageInfo, Failure> {
    let mut header = [0u8; 12];
    source.read_exact(&mut header)?;
    if &header[0..4] != b"RIFF" || &header[8..12] != b"WEBP" {
        return Err(Failure::Malformed);
    }
    let mut width = 0u32;
    let mut height = 0u32;
    let mut frames = None;
    let mut frame_count = 0u32;
    let mut animated = false;
    while !source.at_end() {
        let mut chunk = [0u8; 8];
        source.read_exact(&mut chunk)?;
        let fourcc = [chunk[0], chunk[1], chunk[2], chunk[3]];
        let size = u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]) as u64;
        match fourcc {
            [b'V', b'P', b'8', b' '] => {
                if size < 10 {
                    return Err(Failure::Malformed);
                }
                let mut data = [0u8; 10];
                source.read_exact(&mut data)?;
                if data[3..6] != [0x9D, 0x01, 0x2A] {
                    return Err(Failure::Malformed);
                }
                width = (u16::from_le_bytes([data[6], data[7]]) & 0x3FFF) as u32;
                height = (u16::from_le_bytes([data[8], data[9]]) & 0x3FFF) as u32;
                skip_chunk_rest(source, size, 10)?;
            }
            [b'V', b'P', b'8', b'L'] => {
                if size < 5 {
                    return Err(Failure::Malformed);
                }
                let mut data = [0u8; 5];
                source.read_exact(&mut data)?;
                if data[0] != 0x2F {
                    return Err(Failure::Malformed);
                }
                let bits = u32::from_le_bytes([data[1], data[2], data[3], data[4]]);
                width = (bits & 0x3FFF) + 1;
                height = ((bits >> 14) & 0x3FFF) + 1;
                skip_chunk_rest(source, size, 5)?;
            }
            [b'V', b'P', b'8', b'X'] => {
                if size < 10 {
                    return Err(Failure::Malformed);
                }
                let mut data = [0u8; 10];
                source.read_exact(&mut data)?;
                animated = data[0] & 0x02 != 0;
                width = 1 + u32::from_le_bytes([data[4], data[5], data[6], 0]);
                height = 1 + u32::from_le_bytes([data[7], data[8], data[9], 0]);
                skip_chunk_rest(source, size, 10)?;
            }
            [b'A', b'N', b'M', b'F'] => {
                frame_count = frame_count.saturating_add(1);
                frames = Some(frame_count);
                let canvas = width as u64 * height as u64;
                if frame_count > limits.max_frames
                    || (frame_count as u64).saturating_mul(canvas) > limits.max_total_pixels
                {
                    return Err(Failure::TooLarge(TooLargeReason::Frames {
                        frames: frame_count,
                        width,
                        height,
                        limit: limits.max_total_pixels,
                    }));
                }
                skip_chunk_rest(source, size, 0)?;
            }
            _ => skip_chunk_rest(source, size, 0)?,
        }
    }
    // A VP8X container that declares animation must contain at least one frame.
    if animated && frames.is_none() {
        return Err(Failure::Malformed);
    }
    Ok(ImageInfo {
        format: ImageFormat::Webp,
        width,
        height,
        frames,
    })
}

/// Skip the unread payload of a RIFF chunk plus its padding byte.
fn skip_chunk_rest(source: &mut impl Source, size: u64, consumed: u64) -> Result<(), Failure> {
    let rest = size.saturating_sub(consumed);
    source.skip(rest + (size & 1))
}

/// Bounded byte source: a slice (for [`probe_bytes`]) or a file (for
/// [`probe_workspace_file`]). Reads are exact; skips clamp at EOF.
trait Source {
    fn read_exact(&mut self, buffer: &mut [u8]) -> Result<(), Failure>;
    fn skip(&mut self, count: u64) -> Result<(), Failure>;
    fn at_end(&self) -> bool;
}

struct SliceSource<'a> {
    bytes: &'a [u8],
    position: usize,
}

impl Source for SliceSource<'_> {
    fn read_exact(&mut self, buffer: &mut [u8]) -> Result<(), Failure> {
        let end = self
            .position
            .checked_add(buffer.len())
            .ok_or(Failure::Malformed)?;
        if end > self.bytes.len() {
            return Err(Failure::Malformed);
        }
        buffer.copy_from_slice(&self.bytes[self.position..end]);
        self.position = end;
        Ok(())
    }

    fn skip(&mut self, count: u64) -> Result<(), Failure> {
        let target = (self.position as u64)
            .saturating_add(count)
            .min(self.bytes.len() as u64);
        self.position = target as usize;
        Ok(())
    }

    fn at_end(&self) -> bool {
        self.position >= self.bytes.len()
    }
}

struct FileSource {
    file: BufReader<File>,
    position: u64,
    length: u64,
}

impl FileSource {
    fn new(file: File, length: u64) -> Self {
        Self {
            file: BufReader::new(file),
            position: 0,
            length,
        }
    }
}

impl Source for FileSource {
    fn read_exact(&mut self, buffer: &mut [u8]) -> Result<(), Failure> {
        if self.position.saturating_add(buffer.len() as u64) > self.length {
            return Err(Failure::Malformed);
        }
        self.file.read_exact(buffer).map_err(|error| {
            if error.kind() == ErrorKind::UnexpectedEof {
                Failure::Malformed
            } else {
                Failure::Io(error.to_string())
            }
        })?;
        self.position += buffer.len() as u64;
        Ok(())
    }

    fn skip(&mut self, count: u64) -> Result<(), Failure> {
        let target = self.position.saturating_add(count).min(self.length);
        let delta = target - self.position;
        if delta > 0 {
            self.file
                .seek(SeekFrom::Current(delta as i64))
                .map_err(|error| Failure::Io(error.to_string()))?;
            self.position = target;
        }
        Ok(())
    }

    fn at_end(&self) -> bool {
        self.position >= self.length
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn probe(bytes: &[u8]) -> ImageProbe {
        probe_bytes(bytes, ImageLimits::default())
    }

    /// Limits high enough to inspect a header's declared dimensions without
    /// the preview budget intervening.
    fn probe_unbounded(bytes: &[u8]) -> ImageProbe {
        probe_bytes(
            bytes,
            ImageLimits {
                max_bytes: u64::MAX,
                max_pixels: u64::MAX,
                max_frames: u32::MAX,
                max_total_pixels: u64::MAX,
            },
        )
    }

    fn png_chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let mut chunk = Vec::new();
        chunk.extend_from_slice(&(data.len() as u32).to_be_bytes());
        chunk.extend_from_slice(kind);
        chunk.extend_from_slice(data);
        // CRCs are not validated by the probe; the length walk must still skip them.
        chunk.extend_from_slice(&[0u8; 4]);
        chunk
    }

    fn png_ihdr(width: u32, height: u32) -> Vec<u8> {
        let mut data = Vec::new();
        data.extend_from_slice(&width.to_be_bytes());
        data.extend_from_slice(&height.to_be_bytes());
        data.extend_from_slice(&[8, 6, 0, 0, 0]);
        png_chunk(b"IHDR", &data)
    }

    fn png(width: u32, height: u32) -> Vec<u8> {
        let mut bytes = PNG_SIGNATURE.to_vec();
        bytes.extend_from_slice(&png_ihdr(width, height));
        bytes
    }

    fn apng(width: u32, height: u32, frames: u32) -> Vec<u8> {
        let mut bytes = PNG_SIGNATURE.to_vec();
        bytes.extend_from_slice(&png_ihdr(width, height));
        let mut actl = Vec::new();
        actl.extend_from_slice(&frames.to_be_bytes());
        actl.extend_from_slice(&0u32.to_be_bytes());
        bytes.extend_from_slice(&png_chunk(b"acTL", &actl));
        bytes.extend_from_slice(&png_chunk(b"IDAT", &[0u8; 8]));
        bytes
    }

    fn jpeg(width: u16, height: u16) -> Vec<u8> {
        let mut bytes = vec![0xFF, 0xD8];
        // APP0 segment with a 16-byte length field and 14 payload bytes.
        bytes.extend_from_slice(&[0xFF, 0xE0, 0x00, 0x10]);
        bytes.extend_from_slice(&[0u8; 14]);
        // SOF0: length 17, precision 8, then height and width.
        bytes.extend_from_slice(&[0xFF, 0xC0, 0x00, 0x11, 0x08]);
        bytes.extend_from_slice(&height.to_be_bytes());
        bytes.extend_from_slice(&width.to_be_bytes());
        bytes.extend_from_slice(&[0x03, 0x01, 0x11, 0x00, 0x02, 0x11, 0x01, 0x03, 0x11, 0x01]);
        bytes
    }

    fn bmp(width: i32, height: i32) -> Vec<u8> {
        let mut bytes = b"BM".to_vec();
        bytes.extend_from_slice(&[0u8; 12]);
        bytes.extend_from_slice(&40u32.to_le_bytes());
        bytes.extend_from_slice(&width.to_le_bytes());
        bytes.extend_from_slice(&height.to_le_bytes());
        bytes
    }

    fn webp_file(chunks: &[u8]) -> Vec<u8> {
        let mut bytes = b"RIFF".to_vec();
        bytes.extend_from_slice(&((chunks.len() + 4) as u32).to_le_bytes());
        bytes.extend_from_slice(b"WEBP");
        bytes.extend_from_slice(chunks);
        bytes
    }

    fn webp_chunk(fourcc: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let mut chunk = Vec::with_capacity(8 + data.len() + 1);
        chunk.extend_from_slice(fourcc);
        chunk.extend_from_slice(&(data.len() as u32).to_le_bytes());
        chunk.extend_from_slice(data);
        if data.len() % 2 == 1 {
            chunk.push(0);
        }
        chunk
    }

    fn webp_vp8(width: u16, height: u16) -> Vec<u8> {
        let mut data = vec![0, 0, 0];
        data.extend_from_slice(&[0x9D, 0x01, 0x2A]);
        data.extend_from_slice(&(width & 0x3FFF).to_le_bytes());
        data.extend_from_slice(&(height & 0x3FFF).to_le_bytes());
        webp_file(&webp_chunk(b"VP8 ", &data))
    }

    fn webp_vp8l(width: u32, height: u32) -> Vec<u8> {
        let bits = (width - 1) | ((height - 1) << 14);
        let mut data = vec![0x2F];
        data.extend_from_slice(&bits.to_le_bytes());
        webp_file(&webp_chunk(b"VP8L", &data))
    }

    fn webp_vp8x(width: u32, height: u32, animated: bool, frames: u32) -> Vec<u8> {
        let mut data = vec![if animated { 0x02 } else { 0 }, 0, 0, 0];
        let width_bytes = (width - 1).to_le_bytes();
        let height_bytes = (height - 1).to_le_bytes();
        data.extend_from_slice(&width_bytes[..3]);
        data.extend_from_slice(&height_bytes[..3]);
        let mut chunks = webp_chunk(b"VP8X", &data);
        if animated {
            chunks.extend_from_slice(&webp_chunk(b"ANIM", &[0u8; 6]));
            for _ in 0..frames {
                chunks.extend_from_slice(&webp_chunk(b"ANMF", &[0u8; 16]));
            }
        }
        webp_file(&chunks)
    }

    fn gif(width: u16, height: u16, frames: u16) -> Vec<u8> {
        let mut bytes = GIF89A.to_vec();
        bytes.extend_from_slice(&width.to_le_bytes());
        bytes.extend_from_slice(&height.to_le_bytes());
        bytes.push(0); // no global color table
        bytes.push(0); // background color index
        bytes.push(0); // pixel aspect ratio
        for _ in 0..frames {
            // Graphic control extension: block size 4, payload 4, terminator 0.
            bytes.extend_from_slice(&[0x21, 0xF9, 0x04, 0x00, 0x0A, 0x00, 0x00, 0x00]);
            bytes.push(0x2C); // image descriptor
            bytes.extend_from_slice(&0u16.to_le_bytes()); // left
            bytes.extend_from_slice(&0u16.to_le_bytes()); // top
            bytes.extend_from_slice(&width.to_le_bytes());
            bytes.extend_from_slice(&height.to_le_bytes());
            bytes.push(0); // no local color table
            bytes.push(0x02); // LZW minimum code size
            // One sub-block of fake image data, then the terminator.
            bytes.extend_from_slice(&[0x02, 0x4C, 0x01, 0x00]);
        }
        bytes.push(0x3B); // trailer
        bytes
    }

    fn temp_dir(name: &str) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!("cob-fs-image-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn reads_dimensions_from_each_supported_header() {
        assert_eq!(
            probe(&png(640, 480)),
            ImageProbe::Ok(ImageInfo {
                format: ImageFormat::Png,
                width: 640,
                height: 480,
                frames: None,
            })
        );
        assert_eq!(
            probe(&jpeg(1920, 1080)),
            ImageProbe::Ok(ImageInfo {
                format: ImageFormat::Jpeg,
                width: 1920,
                height: 1080,
                frames: None,
            })
        );
        assert_eq!(
            probe(&gif(32, 24, 1)),
            ImageProbe::Ok(ImageInfo {
                format: ImageFormat::Gif,
                width: 32,
                height: 24,
                frames: Some(1),
            })
        );
        assert_eq!(
            probe(&bmp(800, -600)),
            ImageProbe::Ok(ImageInfo {
                format: ImageFormat::Bmp,
                width: 800,
                height: 600,
                frames: None,
            })
        );
    }

    #[test]
    fn reads_dimensions_from_each_webp_header() {
        assert_eq!(
            probe(&webp_vp8(640, 480)),
            ImageProbe::Ok(ImageInfo {
                format: ImageFormat::Webp,
                width: 640,
                height: 480,
                frames: None,
            })
        );
        assert_eq!(
            probe(&webp_vp8l(1200, 900)),
            ImageProbe::Ok(ImageInfo {
                format: ImageFormat::Webp,
                width: 1200,
                height: 900,
                frames: None,
            })
        );
        assert_eq!(
            probe_unbounded(&webp_vp8x(30_000, 20_000, false, 0)),
            ImageProbe::Ok(ImageInfo {
                format: ImageFormat::Webp,
                width: 30_000,
                height: 20_000,
                frames: None,
            })
        );
    }

    #[test]
    fn a_webp_bomb_is_refused_in_every_webp_layout() {
        for bytes in [
            webp_vp8(16_000, 16_000),
            webp_vp8l(16_000, 16_000),
            webp_vp8x(30_000, 30_000, false, 0),
        ] {
            assert!(matches!(
                probe(&bytes),
                ImageProbe::TooLarge(TooLargeReason::Pixels { .. })
            ));
        }
        // A normal WebP passes.
        assert!(matches!(probe(&webp_vp8l(800, 600)), ImageProbe::Ok(_)));
    }

    #[test]
    fn a_file_over_the_byte_limit_is_refused_without_reading_it() {
        let root = temp_dir("oversize");
        let path = root.join("oversize.png");
        std::fs::write(&path, b"BM").unwrap();
        let file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        // Sparse on NTFS: the size is checked from metadata before any read.
        file.set_len(MAX_BYTES + 1).unwrap();
        drop(file);

        let fs = LocalFs::new(&root).unwrap();
        assert_eq!(
            probe_workspace_file(&fs, "oversize.png"),
            ImageProbe::TooLarge(TooLargeReason::Bytes {
                size: MAX_BYTES + 1,
                limit: MAX_BYTES,
            })
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn probe_bytes_rejects_a_buffer_over_the_byte_limit() {
        let limits = ImageLimits {
            max_bytes: 4,
            ..ImageLimits::default()
        };
        assert_eq!(
            probe_bytes(b"12345", limits),
            ImageProbe::TooLarge(TooLargeReason::Bytes { size: 5, limit: 4 })
        );
    }

    #[test]
    fn a_decompression_bomb_is_refused_by_pixel_count() {
        let (width, height) = (20_000, 20_000);
        assert_eq!(
            probe(&png(width, height)),
            ImageProbe::TooLarge(TooLargeReason::Pixels {
                width,
                height,
                limit: MAX_PIXELS,
            })
        );
        assert!(matches!(probe(&png(100, 100)), ImageProbe::Ok(_)));
        assert_eq!(
            probe(&jpeg(16_000, 16_000)),
            ImageProbe::TooLarge(TooLargeReason::Pixels {
                width: 16_000,
                height: 16_000,
                limit: MAX_PIXELS,
            })
        );
    }

    #[test]
    fn unknown_headers_are_not_refused() {
        assert_eq!(
            probe(b"not an image"),
            ImageProbe::Ok(ImageInfo {
                format: ImageFormat::Unknown,
                width: 0,
                height: 0,
                frames: None,
            })
        );
        assert!(matches!(
            probe(b""),
            ImageProbe::Ok(ImageInfo {
                format: ImageFormat::Unknown,
                ..
            })
        ));
    }

    #[test]
    fn a_malformed_known_format_is_refused_instead_of_decoded() {
        // Recognised magic but no complete IHDR: the canvas size is unknown,
        // so the probe must not fail open.
        assert_eq!(
            probe(PNG_SIGNATURE),
            ImageProbe::Unreadable(UnreadableReason::Malformed)
        );
        assert_eq!(
            probe(&[0xFF, 0xD8]),
            ImageProbe::Unreadable(UnreadableReason::Malformed)
        );
        // A GIF header without a single frame is malformed, not a still image.
        assert_eq!(
            probe(b"GIF89a\x01\x00\x01\x00\x00\x00\x00"),
            ImageProbe::Unreadable(UnreadableReason::Malformed)
        );
    }

    #[test]
    fn jpeg_fill_bytes_before_a_marker_are_skipped() {
        let (width, height) = (320u32, 200u32);
        let mut bytes = vec![0xFF, 0xD8, 0xFF, 0xFF, 0xC0, 0x00, 0x11, 0x08];
        bytes.extend_from_slice(&(height as u16).to_be_bytes());
        bytes.extend_from_slice(&(width as u16).to_be_bytes());
        bytes.extend_from_slice(&[0x03, 0x01, 0x11, 0x00, 0x02, 0x11, 0x01, 0x03, 0x11, 0x01]);
        assert_eq!(
            probe(&bytes),
            ImageProbe::Ok(ImageInfo {
                format: ImageFormat::Jpeg,
                width,
                height,
                frames: None,
            })
        );
    }

    #[test]
    fn a_modest_animated_gif_is_allowed() {
        assert_eq!(
            probe(&gif(100, 100, 10)),
            ImageProbe::Ok(ImageInfo {
                format: ImageFormat::Gif,
                width: 100,
                height: 100,
                frames: Some(10),
            })
        );
    }

    #[test]
    fn an_animated_gif_over_the_frame_budget_is_refused() {
        // 600 frames of a small canvas: the 500-frame cap is the binding
        // limit, not the total pixel budget.
        let result = probe(&gif(100, 100, 600));
        assert!(
            matches!(
                result,
                ImageProbe::TooLarge(TooLargeReason::Frames { frames, .. }) if frames > MAX_FRAMES
            ),
            "{result:?}"
        );
    }

    #[test]
    fn a_small_apng_is_allowed_and_its_actl_count_is_used() {
        assert_eq!(
            probe(&apng(100, 100, 3)),
            ImageProbe::Ok(ImageInfo {
                format: ImageFormat::Png,
                width: 100,
                height: 100,
                frames: Some(3),
            })
        );
    }

    #[test]
    fn an_apng_over_the_total_pixel_budget_is_refused() {
        // 300 frames × 400×400 = 48 MP, below the frame cap but over the
        // 32 MP total budget.
        let result = probe(&apng(400, 400, 300));
        assert!(
            matches!(
                result,
                ImageProbe::TooLarge(TooLargeReason::Frames {
                    frames: 300,
                    width: 400,
                    height: 400,
                    ..
                })
            ),
            "{result:?}"
        );
    }

    #[test]
    fn an_apng_with_a_zero_frame_count_is_refused() {
        assert_eq!(
            probe(&apng(100, 100, 0)),
            ImageProbe::Unreadable(UnreadableReason::Malformed)
        );
    }

    #[test]
    fn a_small_animated_webp_is_allowed() {
        assert_eq!(
            probe(&webp_vp8x(100, 100, true, 4)),
            ImageProbe::Ok(ImageInfo {
                format: ImageFormat::Webp,
                width: 100,
                height: 100,
                frames: Some(4),
            })
        );
    }

    #[test]
    fn an_animated_webp_over_the_total_pixel_budget_is_refused() {
        // 400×400 canvas: the walk stops as soon as the total decoded-pixel
        // budget is crossed (frame 201), rather than reading all 300 ANMFs.
        let result = probe(&webp_vp8x(400, 400, true, 300));
        assert!(
            matches!(
                result,
                ImageProbe::TooLarge(TooLargeReason::Frames { frames, width: 400, height: 400, .. }) if frames > 200
            ),
            "{result:?}"
        );
    }

    #[test]
    fn an_animated_webp_without_anmf_is_refused() {
        let mut data = vec![0x02, 0, 0, 0];
        let width_bytes = (100u32 - 1).to_le_bytes();
        let height_bytes = (100u32 - 1).to_le_bytes();
        data.extend_from_slice(&width_bytes[..3]);
        data.extend_from_slice(&height_bytes[..3]);
        let bytes = webp_file(&webp_chunk(b"VP8X", &data));
        assert_eq!(
            probe(&bytes),
            ImageProbe::Unreadable(UnreadableReason::Malformed)
        );
    }

    #[test]
    fn gif_color_tables_and_sub_blocks_are_skipped() {
        let mut bytes = GIF89A.to_vec();
        bytes.extend_from_slice(&2u16.to_le_bytes());
        bytes.extend_from_slice(&2u16.to_le_bytes());
        // Global color table present, 2 entries (2^(0+1) × 3 bytes).
        bytes.push(0x80);
        bytes.push(0);
        bytes.push(0);
        bytes.extend_from_slice(&[0u8; 6]);
        // Application extension with an 11-byte identifier and one sub-block.
        bytes.extend_from_slice(&[0x21, 0xFF, 11]);
        bytes.extend_from_slice(b"NETSCAPE2.0");
        bytes.extend_from_slice(&[3, 1, 0, 0, 0]);
        // One image with a local color table and a multi-block payload.
        bytes.push(0x2C);
        bytes.extend_from_slice(&0u16.to_le_bytes());
        bytes.extend_from_slice(&0u16.to_le_bytes());
        bytes.extend_from_slice(&2u16.to_le_bytes());
        bytes.extend_from_slice(&2u16.to_le_bytes());
        bytes.push(0x80); // local color table, 2 entries
        bytes.extend_from_slice(&[0u8; 6]);
        bytes.push(2); // LZW minimum code size
        bytes.extend_from_slice(&[3, 1, 2, 3, 2, 4, 5, 0]);
        bytes.push(0x3B);

        assert_eq!(
            probe(&bytes),
            ImageProbe::Ok(ImageInfo {
                format: ImageFormat::Gif,
                width: 2,
                height: 2,
                frames: Some(1),
            })
        );
    }

    #[test]
    fn a_malformed_gif_block_is_refused() {
        let mut bytes = gif(10, 10, 1);
        // Replace the trailer with an unknown block introducer.
        *bytes.last_mut().unwrap() = 0xFF;
        assert_eq!(
            probe(&bytes),
            ImageProbe::Unreadable(UnreadableReason::Malformed)
        );
    }

    #[test]
    fn a_missing_local_file_is_refused() {
        let root = temp_dir("missing");
        let fs = LocalFs::new(&root).unwrap();
        assert_eq!(
            probe_workspace_file(&fs, "does-not-exist.png"),
            ImageProbe::Unreadable(UnreadableReason::NotFound)
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn workspace_containment_rejects_paths_outside_the_root() {
        let root = temp_dir("containment");
        let fs = LocalFs::new(&root).unwrap();
        assert_eq!(
            probe_workspace_file(&fs, "../outside.png"),
            ImageProbe::Unreadable(UnreadableReason::InvalidPath)
        );
        assert_eq!(
            probe_workspace_file(&fs, "/etc/passwd"),
            ImageProbe::Unreadable(UnreadableReason::InvalidPath)
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_workspace_file_is_probed_through_the_fs_layer() {
        let root = temp_dir("workspace-file");
        std::fs::write(root.join("still.png"), png(640, 480)).unwrap();
        std::fs::write(root.join("anim.gif"), gif(32, 24, 3)).unwrap();
        let fs = LocalFs::new(&root).unwrap();

        assert_eq!(
            probe_workspace_file(&fs, "still.png"),
            ImageProbe::Ok(ImageInfo {
                format: ImageFormat::Png,
                width: 640,
                height: 480,
                frames: None,
            })
        );
        assert_eq!(
            probe_workspace_file(&fs, "anim.gif"),
            ImageProbe::Ok(ImageInfo {
                format: ImageFormat::Gif,
                width: 32,
                height: 24,
                frames: Some(3),
            })
        );
        let _ = std::fs::remove_dir_all(root);
    }
}
