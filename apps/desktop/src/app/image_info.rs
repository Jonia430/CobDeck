//! Viewer policy for image previews.
//!
//! The probing itself lives in `cob-fs::image`: it is pure, testable and
//! resolves local paths through `LocalFs` containment instead of opening a
//! caller-supplied absolute path. This module only maps a probe result to the
//! refusal the viewer paints.

use cob_fs::FileContent;
use cob_fs::image::{ImageLimits, ImageProbe, TooLargeReason};

/// Why an image may not be previewed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ImageLimit {
    Bytes(u64),
    Pixels {
        width: u32,
        height: u32,
    },
    /// An animation whose frame count or total decoded pixels exceed the
    /// budget.
    Frames {
        frames: u32,
        width: u32,
        height: u32,
    },
    /// The format is known but its header could not be read or parsed, so the
    /// canvas size cannot be bounded. Refuse instead of passing it to the
    /// decoder on trust.
    Unreadable,
}

impl ImageLimit {
    fn from_probe(probe: ImageProbe) -> Option<Self> {
        match probe {
            ImageProbe::Ok(_) => None,
            ImageProbe::Unreadable(_) => Some(Self::Unreadable),
            ImageProbe::TooLarge(TooLargeReason::Bytes { size, .. }) => Some(Self::Bytes(size)),
            ImageProbe::TooLarge(TooLargeReason::Pixels { width, height, .. }) => {
                Some(Self::Pixels { width, height })
            }
            ImageProbe::TooLarge(TooLargeReason::Frames {
                frames,
                width,
                height,
                ..
            }) => Some(Self::Frames {
                frames,
                width,
                height,
            }),
        }
    }
}

/// Bytes already in hand (a remote image's SFTP read, or a staged copy).
pub(super) fn limit_for_bytes(bytes: &[u8]) -> Option<ImageLimit> {
    ImageLimit::from_probe(cob_fs::image::probe_bytes(bytes, ImageLimits::default()))
}

/// A local file read through the workspace file system. The relative path is
/// re-resolved through `LocalFs`, so containment is enforced here as well.
pub(super) fn limit_for_content(content: &FileContent) -> Option<ImageLimit> {
    let Some(root) = content.root.as_deref() else {
        // A buffer without a workspace root has no path we can validate.
        return Some(ImageLimit::Unreadable);
    };
    ImageLimit::from_probe(cob_fs::image::probe_under_root(root, &content.path))
}

#[cfg(test)]
mod tests {
    use super::*;
    use cob_fs::image::{ImageFormat, ImageInfo, UnreadableReason};

    #[test]
    fn a_successful_probe_produces_no_refusal() {
        let info = ImageInfo {
            format: ImageFormat::Png,
            width: 10,
            height: 10,
            frames: None,
        };
        assert_eq!(ImageLimit::from_probe(ImageProbe::Ok(info)), None);
    }

    #[test]
    fn every_too_large_and_unreadable_reason_maps_to_a_refusal() {
        assert_eq!(
            ImageLimit::from_probe(ImageProbe::TooLarge(TooLargeReason::Bytes {
                size: 40_000_000,
                limit: cob_fs::image::MAX_BYTES
            })),
            Some(ImageLimit::Bytes(40_000_000))
        );
        assert_eq!(
            ImageLimit::from_probe(ImageProbe::TooLarge(TooLargeReason::Pixels {
                width: 20_000,
                height: 20_000,
                limit: cob_fs::image::MAX_PIXELS
            })),
            Some(ImageLimit::Pixels {
                width: 20_000,
                height: 20_000
            })
        );
        assert_eq!(
            ImageLimit::from_probe(ImageProbe::TooLarge(TooLargeReason::Frames {
                frames: 900,
                width: 100,
                height: 100,
                limit: cob_fs::image::MAX_TOTAL_PIXELS
            })),
            Some(ImageLimit::Frames {
                frames: 900,
                width: 100,
                height: 100
            })
        );
        assert_eq!(
            ImageLimit::from_probe(ImageProbe::Unreadable(UnreadableReason::Malformed)),
            Some(ImageLimit::Unreadable)
        );
    }

    #[test]
    fn a_local_image_without_a_validated_root_is_refused() {
        let content = FileContent {
            path: "img.png".to_string(),
            abs_path: std::path::PathBuf::from("img.png"),
            root: None,
            text: String::new(),
            etag: String::new(),
            mtime: 0,
            size: 0,
            language: "image".to_string(),
            binary: true,
            image: true,
            truncated: false,
            line_count: 0,
            encoding: cob_fs::TextEncoding::Utf8,
            eol: cob_fs::LineEnding::Lf,
        };
        assert_eq!(limit_for_content(&content), Some(ImageLimit::Unreadable));
    }
}
