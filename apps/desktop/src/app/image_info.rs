//! Image bounds probe for the viewer.
//!
//! GPUI's asset loader decodes the whole bitmap before the canvas can paint
//! it, so a compressed image with a huge canvas (a "decompression bomb") or a
//! very large file would be fully decoded into memory. The viewer reads a
//! bounded header slice first and refuses to hand such files to the loader.

use std::path::Path;

/// Decoded previews are capped at 32 MP, roughly 128 MB of RGBA per bitmap.
/// Larger images are usually scans or maps that are better opened externally.
pub(super) const IMAGE_PIXEL_LIMIT: u64 = 32_000_000;

/// Preview files larger than this are refused before the loader reads them.
pub(super) const IMAGE_BYTE_LIMIT: u64 = 32 * 1024 * 1024;

/// Header bytes read from disk when probing dimensions.
const PROBE_BYTES: usize = 64 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ImageLimit {
    Bytes(u64),
    Pixels {
        width: u32,
        height: u32,
    },
    /// The format is known but its header could not be read or parsed, so the
    /// canvas size cannot be bounded. Refuse instead of passing it to the
    /// decoder on trust.
    Unreadable,
}

/// Why `bytes` may not be previewed, or `None` when the viewer may decode it.
/// Unknown formats are allowed: the probe only refuses what it can prove is
/// too large, and known formats whose header is malformed.
pub(super) fn limit_for_bytes(bytes: &[u8]) -> Option<ImageLimit> {
    if bytes.len() as u64 > IMAGE_BYTE_LIMIT {
        return Some(ImageLimit::Bytes(bytes.len() as u64));
    }
    match probe_dimensions(bytes) {
        Some((width, height)) => pixel_limit(width, height),
        None if is_known_image(bytes) => Some(ImageLimit::Unreadable),
        None => None,
    }
}

/// File-backed variant used for local images, which the asset loader reads
/// directly from disk instead of from a buffer.
pub(super) fn limit_for_path(path: &Path) -> Option<ImageLimit> {
    let metadata = match std::fs::metadata(path) {
        Ok(metadata) => metadata,
        // The file may have vanished; the viewer should show a refusal, not
        // hand the path to the decoder.
        Err(_) => return Some(ImageLimit::Unreadable),
    };
    if metadata.len() > IMAGE_BYTE_LIMIT {
        return Some(ImageLimit::Bytes(metadata.len()));
    }
    use std::io::Read;
    let mut file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(_) => return Some(ImageLimit::Unreadable),
    };
    let length = PROBE_BYTES.min(metadata.len() as usize);
    let mut head = vec![0u8; length];
    if file.read_exact(&mut head).is_err() {
        return Some(ImageLimit::Unreadable);
    }
    match probe_dimensions(&head) {
        Some((width, height)) => pixel_limit(width, height),
        None if is_known_image(&head) => Some(ImageLimit::Unreadable),
        None => None,
    }
}

fn pixel_limit(width: u32, height: u32) -> Option<ImageLimit> {
    (width as u64 * height as u64 > IMAGE_PIXEL_LIMIT)
        .then_some(ImageLimit::Pixels { width, height })
}

/// Whether the magic bytes name a format whose dimensions we are supposed to
/// be able to read. A known format that `probe_dimensions` cannot parse is
/// malformed or truncated, not "unknown and therefore safe".
fn is_known_image(bytes: &[u8]) -> bool {
    bytes.starts_with(b"\x89PNG\r\n\x1a\n")
        || bytes.starts_with(b"GIF87a")
        || bytes.starts_with(b"GIF89a")
        || bytes.starts_with(b"BM")
        || bytes.starts_with(&[0xFF, 0xD8])
        || (bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP")
}

/// Width and height from the image header, for the formats the viewer
/// supports. SVG, ICO and AVIF return `None` and are bounded by file size
/// only.
pub(super) fn probe_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return png_dimensions(bytes);
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return gif_dimensions(bytes);
    }
    if bytes.starts_with(b"BM") {
        return bmp_dimensions(bytes);
    }
    if bytes.starts_with(&[0xFF, 0xD8]) {
        return jpeg_dimensions(bytes);
    }
    if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return webp_dimensions(bytes);
    }
    None
}

fn png_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    let ihdr = bytes.get(16..24)?;
    let width = u32::from_be_bytes(ihdr[0..4].try_into().ok()?);
    let height = u32::from_be_bytes(ihdr[4..8].try_into().ok()?);
    (width > 0 && height > 0).then_some((width, height))
}

fn gif_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    let header = bytes.get(6..10)?;
    let width = u16::from_le_bytes([header[0], header[1]]) as u32;
    let height = u16::from_le_bytes([header[2], header[3]]) as u32;
    (width > 0 && height > 0).then_some((width, height))
}

fn bmp_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    let header_size = u32::from_le_bytes(bytes.get(14..18)?.try_into().ok()?);
    if header_size == 12 {
        let width = u16::from_le_bytes(bytes.get(18..20)?.try_into().ok()?) as u32;
        let height = u16::from_le_bytes(bytes.get(20..22)?.try_into().ok()?) as u32;
        return (width > 0 && height > 0).then_some((width, height));
    }
    let width = i32::from_le_bytes(bytes.get(18..22)?.try_into().ok()?);
    // A negative height means a top-down bitmap; the canvas size is the same.
    let height = i32::from_le_bytes(bytes.get(22..26)?.try_into().ok()?).unsigned_abs();
    (width > 0 && height > 0).then_some((width as u32, height))
}

fn jpeg_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    let mut index = 2;
    while index + 4 <= bytes.len() {
        if bytes[index] != 0xFF {
            index += 1;
            continue;
        }
        let marker = bytes[index + 1];
        // Any number of 0xFF fill bytes may precede a marker.
        if marker == 0xFF {
            index += 1;
            continue;
        }
        // Standalone markers carry no length field.
        if marker == 0xD8 || marker == 0x01 || (0xD0..=0xD7).contains(&marker) {
            index += 2;
            continue;
        }
        // End of image or the entropy-coded scan: no more headers.
        if marker == 0xD9 || marker == 0xDA {
            return None;
        }
        let segment = u16::from_be_bytes([bytes[index + 2], bytes[index + 3]]) as usize;
        if segment < 2 {
            return None;
        }
        let is_frame = matches!(
            marker,
            0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF
        );
        if is_frame {
            // [precision][height hi/lo][width hi/lo] after the length field.
            let header = bytes.get(index + 4..index + 9)?;
            let height = u16::from_be_bytes([header[1], header[2]]) as u32;
            let width = u16::from_be_bytes([header[3], header[4]]) as u32;
            return (width > 0 && height > 0).then_some((width, height));
        }
        index += 2 + segment;
    }
    None
}

fn webp_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    match bytes.get(12..16)? {
        b"VP8 " => {
            // 3-byte frame tag, start code, then 14-bit dimensions.
            let header = bytes.get(20..30)?;
            if header[3..6] != [0x9D, 0x01, 0x2A] {
                return None;
            }
            let width = (u16::from_le_bytes([header[6], header[7]]) & 0x3FFF) as u32;
            let height = (u16::from_le_bytes([header[8], header[9]]) & 0x3FFF) as u32;
            (width > 0 && height > 0).then_some((width, height))
        }
        b"VP8L" => {
            let header = bytes.get(20..25)?;
            if header[0] != 0x2F {
                return None;
            }
            let bits = u32::from_le_bytes([header[1], header[2], header[3], header[4]]);
            let width = (bits & 0x3FFF) + 1;
            let height = ((bits >> 14) & 0x3FFF) + 1;
            Some((width, height))
        }
        b"VP8X" => {
            let header = bytes.get(24..30)?;
            let width = 1 + u32::from_le_bytes([header[0], header[1], header[2], 0]);
            let height = 1 + u32::from_le_bytes([header[3], header[4], header[5], 0]);
            Some((width, height))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(width: u32, height: u32) -> Vec<u8> {
        let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
        bytes.extend_from_slice(&13u32.to_be_bytes());
        bytes.extend_from_slice(b"IHDR");
        bytes.extend_from_slice(&width.to_be_bytes());
        bytes.extend_from_slice(&height.to_be_bytes());
        bytes.extend_from_slice(&[8, 6, 0, 0, 0]);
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

    fn webp_vp8(width: u16, height: u16) -> Vec<u8> {
        let mut bytes = b"RIFF".to_vec();
        bytes.extend_from_slice(&0u32.to_le_bytes());
        bytes.extend_from_slice(b"WEBP");
        bytes.extend_from_slice(b"VP8 ");
        bytes.extend_from_slice(&0u32.to_le_bytes());
        bytes.extend_from_slice(&[0, 0, 0]); // frame tag
        bytes.extend_from_slice(&[0x9D, 0x01, 0x2A]); // start code
        bytes.extend_from_slice(&(width & 0x3FFF).to_le_bytes());
        bytes.extend_from_slice(&(height & 0x3FFF).to_le_bytes());
        bytes
    }

    fn webp_vp8l(width: u32, height: u32) -> Vec<u8> {
        let bits = (width - 1) | ((height - 1) << 14);
        let mut bytes = b"RIFF".to_vec();
        bytes.extend_from_slice(&0u32.to_le_bytes());
        bytes.extend_from_slice(b"WEBP");
        bytes.extend_from_slice(b"VP8L");
        bytes.extend_from_slice(&0u32.to_le_bytes());
        bytes.push(0x2F);
        bytes.extend_from_slice(&bits.to_le_bytes());
        bytes
    }

    fn webp_vp8x(width: u32, height: u32) -> Vec<u8> {
        let mut bytes = b"RIFF".to_vec();
        bytes.extend_from_slice(&0u32.to_le_bytes());
        bytes.extend_from_slice(b"WEBP");
        bytes.extend_from_slice(b"VP8X");
        bytes.extend_from_slice(&0u32.to_le_bytes());
        bytes.extend_from_slice(&[0, 0, 0, 0]); // flags and reserved
        let w = (width - 1).to_le_bytes();
        let h = (height - 1).to_le_bytes();
        bytes.extend_from_slice(&w[..3]);
        bytes.extend_from_slice(&h[..3]);
        bytes
    }

    #[test]
    fn reads_dimensions_from_each_supported_header() {
        assert_eq!(probe_dimensions(&png(640, 480)), Some((640, 480)));
        assert_eq!(probe_dimensions(&jpeg(1920, 1080)), Some((1920, 1080)));

        let mut gif = b"GIF89a".to_vec();
        gif.extend_from_slice(&32u16.to_le_bytes());
        gif.extend_from_slice(&24u16.to_le_bytes());
        assert_eq!(probe_dimensions(&gif), Some((32, 24)));

        let mut bmp = b"BM".to_vec();
        bmp.extend_from_slice(&[0u8; 12]);
        bmp.extend_from_slice(&40u32.to_le_bytes());
        bmp.extend_from_slice(&800i32.to_le_bytes());
        bmp.extend_from_slice(&(-600i32).to_le_bytes());
        assert_eq!(probe_dimensions(&bmp), Some((800, 600)));
    }

    #[test]
    fn reads_dimensions_from_each_webp_header() {
        assert_eq!(probe_dimensions(&webp_vp8(640, 480)), Some((640, 480)));
        assert_eq!(probe_dimensions(&webp_vp8l(1200, 900)), Some((1200, 900)));
        assert_eq!(
            probe_dimensions(&webp_vp8x(30_000, 20_000)),
            Some((30_000, 20_000))
        );
    }

    #[test]
    fn a_webp_bomb_is_refused_in_every_webp_layout() {
        assert_eq!(
            limit_for_bytes(&webp_vp8(16_000, 16_000)),
            Some(ImageLimit::Pixels {
                width: 16_000,
                height: 16_000,
            })
        );
        assert_eq!(
            limit_for_bytes(&webp_vp8l(16_000, 16_000)),
            Some(ImageLimit::Pixels {
                width: 16_000,
                height: 16_000,
            })
        );
        assert_eq!(
            limit_for_bytes(&webp_vp8x(30_000, 30_000)),
            Some(ImageLimit::Pixels {
                width: 30_000,
                height: 30_000,
            })
        );
        // A normal WebP passes.
        assert_eq!(limit_for_bytes(&webp_vp8l(800, 600)), None);
    }

    #[test]
    fn a_file_over_the_byte_limit_is_refused_without_reading_it() {
        let path =
            std::env::temp_dir().join(format!("cobdeck-image-oversize-{}.png", std::process::id()));
        let _ = std::fs::remove_file(&path);
        std::fs::write(&path, png(10, 10)).unwrap();
        let file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        // Sparse on NTFS: the size is checked before any content is read.
        file.set_len(IMAGE_BYTE_LIMIT + 1).unwrap();
        drop(file);

        assert_eq!(
            limit_for_path(&path),
            Some(ImageLimit::Bytes(IMAGE_BYTE_LIMIT + 1))
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_decompression_bomb_is_refused_by_pixel_count() {
        let (width, height) = (20_000, 20_000);
        assert_eq!(
            limit_for_bytes(&png(width, height)),
            Some(ImageLimit::Pixels { width, height })
        );
        assert_eq!(limit_for_bytes(&png(100, 100)), None);
        assert_eq!(
            limit_for_bytes(&jpeg(16_000, 16_000)),
            Some(ImageLimit::Pixels {
                width: 16_000,
                height: 16_000,
            })
        );
    }

    #[test]
    fn unknown_headers_are_not_refused() {
        assert_eq!(limit_for_bytes(b"not an image"), None);
        assert_eq!(probe_dimensions(b""), None);
    }

    #[test]
    fn a_malformed_known_format_is_refused_instead_of_decoded() {
        // Recognised magic but no complete IHDR: the canvas size is unknown,
        // so the probe must not fail open.
        assert_eq!(
            limit_for_bytes(b"\x89PNG\r\n\x1a\n"),
            Some(ImageLimit::Unreadable)
        );
        assert_eq!(limit_for_bytes(&[0xFF, 0xD8]), Some(ImageLimit::Unreadable));
    }

    #[test]
    fn jpeg_fill_bytes_before_a_marker_are_skipped() {
        let (width, height) = (320u32, 200u32);
        let mut bytes = vec![0xFF, 0xD8, 0xFF, 0xFF, 0xC0, 0x00, 0x11, 0x08];
        bytes.extend_from_slice(&(height as u16).to_be_bytes());
        bytes.extend_from_slice(&(width as u16).to_be_bytes());
        bytes.extend_from_slice(&[0x03, 0x01, 0x11, 0x00, 0x02, 0x11, 0x01, 0x03, 0x11, 0x01]);
        assert_eq!(probe_dimensions(&bytes), Some((width, height)));
    }

    #[test]
    fn a_missing_local_file_is_refused() {
        let path = std::env::temp_dir().join("cobdeck-image-that-does-not-exist.png");
        let _ = std::fs::remove_file(&path);
        assert_eq!(limit_for_path(&path), Some(ImageLimit::Unreadable));
    }
}
