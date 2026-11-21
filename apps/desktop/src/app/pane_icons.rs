//! Pane-header glyphs: the workspace, split and zoom icons.
//!
//! Each icon is a set of closed polygons in a unit box (0..1), flattened from
//! the provided SVG paths. The split icons keep their holes (opposite winding,
//! so the non-zero fill cuts them out); the zoom brackets are built from the
//! same stroke metrics as the split frame (arm thickness, elbow radius) so the
//! three glyphs read as one set. Painting them instead of using font glyphs
//! keeps them identical in every UI font and lets the theme colour apply.

use gpui::prelude::*;
use gpui::{IntoElement, canvas, px, rgb};

#[derive(Clone, Copy)]
pub(super) enum SvgPathCommand {
    Move(f32, f32),
    Line(f32, f32),
    Quad(f32, f32, f32, f32),
    Cubic(f32, f32, f32, f32, f32, f32),
    Arc(f32, f32, f32, bool, bool, f32, f32),
    Close,
}

pub(super) const NEW_WORKSPACE_ICON: &[SvgPathCommand] = &[
    SvgPathCommand::Move(0.497436, 0.124465),
    SvgPathCommand::Cubic(0.290142, 0.124465, 0.122099, 0.292509, 0.122099, 0.499803),
    SvgPathCommand::Cubic(0.122099, 0.707094, 0.290142, 0.875137, 0.497436, 0.875137),
    SvgPathCommand::Cubic(0.704729, 0.875137, 0.872772, 0.707094, 0.872772, 0.499803),
    SvgPathCommand::Cubic(0.872772, 0.292509, 0.704729, 0.124465, 0.497436, 0.124465),
    SvgPathCommand::Close,
    SvgPathCommand::Move(0.685104, 0.54672),
    SvgPathCommand::Line(0.544353, 0.54672),
    SvgPathCommand::Line(0.544353, 0.687472),
    SvgPathCommand::Cubic(0.544353, 0.713379, 0.523348, 0.734384, 0.497436, 0.734384),
    SvgPathCommand::Cubic(0.471523, 0.734384, 0.450519, 0.713379, 0.450519, 0.687472),
    SvgPathCommand::Line(0.450519, 0.54672),
    SvgPathCommand::Line(0.309768, 0.54672),
    SvgPathCommand::Cubic(0.283861, 0.54672, 0.262851, 0.525711, 0.262851, 0.499803),
    SvgPathCommand::Cubic(0.262851, 0.473891, 0.283861, 0.452881, 0.309768, 0.452881),
    SvgPathCommand::Line(0.450519, 0.452881),
    SvgPathCommand::Line(0.450519, 0.312129),
    SvgPathCommand::Cubic(0.450519, 0.286217, 0.471523, 0.265217, 0.497436, 0.265217),
    SvgPathCommand::Cubic(0.523348, 0.265217, 0.544353, 0.286217, 0.544353, 0.312129),
    SvgPathCommand::Line(0.544353, 0.452881),
    SvgPathCommand::Line(0.685104, 0.452881),
    SvgPathCommand::Cubic(0.711016, 0.452881, 0.732021, 0.473891, 0.732021, 0.499803),
    SvgPathCommand::Cubic(0.732022, 0.525711, 0.711017, 0.54672, 0.685104, 0.54672),
    SvgPathCommand::Close,
];

pub(super) const TIP_ICON: &[SvgPathCommand] = &[
    SvgPathCommand::Move(0.5, 0.0),
    SvgPathCommand::Arc(0.5, 0.5, 0.0, false, false, 0.0, 0.5),
    SvgPathCommand::Arc(0.5, 0.5, 0.0, false, false, 0.5, 1.0),
    SvgPathCommand::Arc(0.5, 0.5, 0.0, false, false, 1.0, 0.5),
    SvgPathCommand::Arc(0.5, 0.5, 0.0, false, false, 0.5, 0.0),
    SvgPathCommand::Close,
    SvgPathCommand::Move(0.5, 0.888889),
    SvgPathCommand::Arc(0.388889, 0.388889, 0.0, true, true, 0.5, 0.111111),
    SvgPathCommand::Arc(0.388889, 0.388889, 0.0, false, true, 0.5, 0.888889),
    SvgPathCommand::Close,
    SvgPathCommand::Move(0.527778, 0.444444),
    SvgPathCommand::Line(0.472222, 0.444444),
    SvgPathCommand::Arc(0.0277778, 0.0277778, 0.0, false, false, 0.444444, 0.472222),
    SvgPathCommand::Line(0.444444, 0.694444),
    SvgPathCommand::Arc(0.0277778, 0.0277778, 0.0, false, false, 0.472222, 0.722222),
    SvgPathCommand::Line(0.527778, 0.722222),
    SvgPathCommand::Arc(0.0277778, 0.0277778, 0.0, false, false, 0.555556, 0.694444),
    SvgPathCommand::Line(0.555556, 0.472222),
    SvgPathCommand::Arc(0.0277778, 0.0277778, 0.0, false, false, 0.527778, 0.444444),
    SvgPathCommand::Close,
    SvgPathCommand::Move(0.527778, 0.277778),
    SvgPathCommand::Line(0.472222, 0.277778),
    SvgPathCommand::Arc(0.0277778, 0.0277778, 0.0, false, false, 0.444444, 0.305556),
    SvgPathCommand::Line(0.444444, 0.361111),
    SvgPathCommand::Arc(0.0277778, 0.0277778, 0.0, false, false, 0.472222, 0.388889),
    SvgPathCommand::Line(0.527778, 0.388889),
    SvgPathCommand::Arc(0.0277778, 0.0277778, 0.0, false, false, 0.555556, 0.361111),
    SvgPathCommand::Line(0.555556, 0.305556),
    SvgPathCommand::Arc(0.0277778, 0.0277778, 0.0, false, false, 0.527778, 0.277778),
    SvgPathCommand::Close,
];

/// Folder provided for the Open themes folder action. The three subpaths are
/// the same contours as the supplied SVG, normalised to the icon viewport.
pub(super) const THEMES_FOLDER_ICON: &[SvgPathCommand] = &[
    SvgPathCommand::Move(0.106026786, 0.785714286),
    SvgPathCommand::Line(0.789397321, 0.785714286),
    SvgPathCommand::Line(0.904799107, 0.500000000),
    SvgPathCommand::Line(0.221316964, 0.500000000),
    SvgPathCommand::Close,
    SvgPathCommand::Move(0.964285714, 0.424107143),
    SvgPathCommand::Line(0.843750000, 0.424107143),
    SvgPathCommand::Line(0.843750000, 0.297321429),
    SvgPathCommand::Cubic(
        0.843750000,
        0.277566965,
        0.827790179,
        0.261607143,
        0.808035714,
        0.261607143,
    ),
    SvgPathCommand::Line(0.456473214, 0.261607143),
    SvgPathCommand::Line(0.325558036, 0.136383929),
    SvgPathCommand::Arc(
        0.009095982,
        0.009095982,
        0.0,
        false,
        false,
        0.319419643,
        0.133928571,
    ),
    SvgPathCommand::Line(0.035714286, 0.133928571),
    SvgPathCommand::Cubic(
        0.015959822,
        0.133928571,
        0.000000000,
        0.149888393,
        0.000000000,
        0.169642857,
    ),
    SvgPathCommand::Line(0.000000000, 0.830357143),
    SvgPathCommand::Cubic(
        0.000000000,
        0.850111606,
        0.015959821,
        0.866071429,
        0.035714286,
        0.866071429,
    ),
    SvgPathCommand::Line(0.814732143, 0.866071429),
    SvgPathCommand::Cubic(
        0.829241071,
        0.866071429,
        0.842410714,
        0.857254465,
        0.847879464,
        0.843750000,
    ),
    SvgPathCommand::Line(0.997433036, 0.473214286),
    SvgPathCommand::Cubic(
        0.999107144,
        0.468973215,
        1.000000000,
        0.464397322,
        1.000000000,
        0.459821429,
    ),
    SvgPathCommand::Cubic(
        1.000000000,
        0.440066965,
        0.984040179,
        0.424107143,
        0.964285714,
        0.424107143,
    ),
    SvgPathCommand::Close,
    SvgPathCommand::Move(0.080357143, 0.214285714),
    SvgPathCommand::Line(0.290736607, 0.214285714),
    SvgPathCommand::Line(0.424218750, 0.341964286),
    SvgPathCommand::Line(0.763392857, 0.341964286),
    SvgPathCommand::Line(0.763392857, 0.424107143),
    SvgPathCommand::Line(0.194196429, 0.424107143),
    SvgPathCommand::Cubic(
        0.179687500,
        0.424107143,
        0.166517857,
        0.432924106,
        0.161049107,
        0.446428571,
    ),
    SvgPathCommand::Line(0.080357143, 0.646428571),
    SvgPathCommand::Line(0.080357143, 0.214285714),
    SvgPathCommand::Close,
    SvgPathCommand::Move(0.789397321, 0.785714286),
    SvgPathCommand::Line(0.106026786, 0.785714286),
    SvgPathCommand::Line(0.221316964, 0.500000000),
    SvgPathCommand::Line(0.904799107, 0.500000000),
    SvgPathCommand::Line(0.789397321, 0.785714286),
    SvgPathCommand::Close,
];

pub(super) const SIDEBAR_COLLAPSE_ICON: &[SvgPathCommand] = &[
    SvgPathCommand::Move(0.0, 0.05),
    SvgPathCommand::Move(0.0375, 0.05),
    SvgPathCommand::Line(0.9625, 0.05),
    SvgPathCommand::Quad(1.0, 0.05, 1.0, 0.0875),
    SvgPathCommand::Line(1.0, 0.0875),
    SvgPathCommand::Quad(1.0, 0.125, 0.9625, 0.125),
    SvgPathCommand::Line(0.0375, 0.125),
    SvgPathCommand::Quad(0.0, 0.125, 0.0, 0.0875),
    SvgPathCommand::Line(0.0, 0.0875),
    SvgPathCommand::Quad(0.0, 0.05, 0.0375, 0.05),
    SvgPathCommand::Close,
    SvgPathCommand::Move(0.45, 0.325),
    SvgPathCommand::Move(0.4875, 0.325),
    SvgPathCommand::Line(0.9625, 0.325),
    SvgPathCommand::Quad(1.0, 0.325, 1.0, 0.3625),
    SvgPathCommand::Line(1.0, 0.3625),
    SvgPathCommand::Quad(1.0, 0.4, 0.9625, 0.4),
    SvgPathCommand::Line(0.4875, 0.4),
    SvgPathCommand::Quad(0.45, 0.4, 0.45, 0.3625),
    SvgPathCommand::Line(0.45, 0.3625),
    SvgPathCommand::Quad(0.45, 0.325, 0.4875, 0.325),
    SvgPathCommand::Close,
    SvgPathCommand::Move(0.45, 0.6),
    SvgPathCommand::Move(0.4875, 0.6),
    SvgPathCommand::Line(0.9625, 0.6),
    SvgPathCommand::Quad(1.0, 0.6, 1.0, 0.6375),
    SvgPathCommand::Line(1.0, 0.6375),
    SvgPathCommand::Quad(1.0, 0.675, 0.9625, 0.675),
    SvgPathCommand::Line(0.4875, 0.675),
    SvgPathCommand::Quad(0.45, 0.675, 0.45, 0.6375),
    SvgPathCommand::Line(0.45, 0.6375),
    SvgPathCommand::Quad(0.45, 0.6, 0.4875, 0.6),
    SvgPathCommand::Close,
    SvgPathCommand::Move(0.0, 0.875),
    SvgPathCommand::Move(0.0375, 0.875),
    SvgPathCommand::Line(0.9625, 0.875),
    SvgPathCommand::Quad(1.0, 0.875, 1.0, 0.9125),
    SvgPathCommand::Line(1.0, 0.9125),
    SvgPathCommand::Quad(1.0, 0.95, 0.9625, 0.95),
    SvgPathCommand::Line(0.0375, 0.95),
    SvgPathCommand::Quad(0.0, 0.95, 0.0, 0.9125),
    SvgPathCommand::Line(0.0, 0.9125),
    SvgPathCommand::Quad(0.0, 0.875, 0.0375, 0.875),
    SvgPathCommand::Close,
    SvgPathCommand::Move(0.019725, 0.47765),
    SvgPathCommand::Line(0.288825, 0.3431),
    SvgPathCommand::Arc(0.025, 0.025, 0.0, false, true, 0.325, 0.36545),
    SvgPathCommand::Line(0.325, 0.63455),
    SvgPathCommand::Arc(0.025, 0.025, 0.0, false, true, 0.288825, 0.6569),
    SvgPathCommand::Line(0.019725, 0.52235),
    SvgPathCommand::Arc(0.025, 0.025, 0.0, false, true, 0.019725, 0.47765),
    SvgPathCommand::Close,
];

pub(super) const SIDEBAR_EXPAND_ICON: &[SvgPathCommand] = &[
    SvgPathCommand::Move(0.9625, 0.05),
    SvgPathCommand::Line(0.0375, 0.05),
    SvgPathCommand::Arc(0.0375, 0.0375, 0.0, false, false, 0.0375, 0.125),
    SvgPathCommand::Line(0.9625, 0.125),
    SvgPathCommand::Arc(0.0375, 0.0375, 0.0, false, false, 0.9625, 0.05),
    SvgPathCommand::Close,
    SvgPathCommand::Move(0.5125, 0.325),
    SvgPathCommand::Line(0.0375, 0.325),
    SvgPathCommand::Arc(0.0375, 0.0375, 0.0, false, false, 0.0375, 0.4),
    SvgPathCommand::Line(0.5125, 0.4),
    SvgPathCommand::Arc(0.0375, 0.0375, 0.0, false, false, 0.5125, 0.325),
    SvgPathCommand::Close,
    SvgPathCommand::Move(0.5125, 0.6),
    SvgPathCommand::Line(0.0375, 0.6),
    SvgPathCommand::Arc(0.0375, 0.0375, 0.0, false, false, 0.0375, 0.675),
    SvgPathCommand::Line(0.5125, 0.675),
    SvgPathCommand::Arc(0.0375, 0.0375, 0.0, false, false, 0.5125, 0.6),
    SvgPathCommand::Close,
    SvgPathCommand::Move(0.9625, 0.875),
    SvgPathCommand::Line(0.0375, 0.875),
    SvgPathCommand::Arc(0.0375, 0.0375, 0.0, false, false, 0.0375, 0.95),
    SvgPathCommand::Line(0.9625, 0.95),
    SvgPathCommand::Arc(0.0375, 0.0375, 0.0, false, false, 0.9625, 0.875),
    SvgPathCommand::Close,
    SvgPathCommand::Move(0.980275, 0.47765),
    SvgPathCommand::Line(0.711175, 0.3431),
    SvgPathCommand::Arc(0.025, 0.025, 0.0, false, false, 0.675, 0.36545),
    SvgPathCommand::Line(0.675, 0.63455),
    SvgPathCommand::Arc(0.025, 0.025, 0.0, false, false, 0.711175, 0.6569),
    SvgPathCommand::Line(0.980275, 0.52235),
    SvgPathCommand::Arc(0.025, 0.025, 0.0, false, false, 0.980275, 0.47765),
    SvgPathCommand::Close,
];

/// The editor-drawer entry in the rail: a pencil with its tip at the lower
/// left, the direction every standard edit icon points. Drawn as a path
/// because the Dingbat pencils (`✎` / `✏`) are mirrored by some UI fonts.
pub(super) const EDIT_PENCIL_ICON: &[SvgPathCommand] = &[
    SvgPathCommand::Move(0.10, 0.90),
    SvgPathCommand::Line(0.171, 0.688),
    SvgPathCommand::Line(0.680, 0.179),
    SvgPathCommand::Line(0.821, 0.320),
    SvgPathCommand::Line(0.312, 0.829),
    SvgPathCommand::Close,
];

/// FILES tree glyphs. These use the same filled-path renderer as the pane
/// headers so they inherit the active theme and stay sharp at small sizes.
pub(super) const FILES_CHEVRON_RIGHT_ICON: &[SvgPathCommand] = &[
    SvgPathCommand::Move(0.30, 0.18),
    SvgPathCommand::Line(0.72, 0.50),
    SvgPathCommand::Line(0.30, 0.82),
    SvgPathCommand::Close,
];

pub(super) const FILES_CHEVRON_DOWN_ICON: &[SvgPathCommand] = &[
    SvgPathCommand::Move(0.18, 0.32),
    SvgPathCommand::Line(0.82, 0.32),
    SvgPathCommand::Line(0.50, 0.72),
    SvgPathCommand::Close,
];

pub(super) const FILES_FOLDER_CLOSED_ICON: &[SvgPathCommand] = &[
    SvgPathCommand::Move(0.10, 0.20),
    SvgPathCommand::Quad(0.10, 0.12, 0.19, 0.12),
    SvgPathCommand::Line(0.38, 0.12),
    SvgPathCommand::Quad(0.43, 0.12, 0.47, 0.16),
    SvgPathCommand::Line(0.58, 0.28),
    SvgPathCommand::Line(0.84, 0.28),
    SvgPathCommand::Quad(0.90, 0.28, 0.90, 0.36),
    SvgPathCommand::Line(0.90, 0.82),
    SvgPathCommand::Quad(0.90, 0.90, 0.82, 0.90),
    SvgPathCommand::Line(0.18, 0.90),
    SvgPathCommand::Quad(0.10, 0.90, 0.10, 0.82),
    SvgPathCommand::Close,
];

pub(super) const FILES_FOLDER_OPEN_ICON: &[SvgPathCommand] = &[
    SvgPathCommand::Move(0.10, 0.22),
    SvgPathCommand::Quad(0.10, 0.14, 0.18, 0.14),
    SvgPathCommand::Line(0.38, 0.14),
    SvgPathCommand::Quad(0.43, 0.14, 0.47, 0.18),
    SvgPathCommand::Line(0.57, 0.30),
    SvgPathCommand::Line(0.84, 0.30),
    SvgPathCommand::Quad(0.89, 0.30, 0.88, 0.36),
    SvgPathCommand::Line(0.84, 0.50),
    SvgPathCommand::Line(0.16, 0.50),
    SvgPathCommand::Quad(0.10, 0.50, 0.10, 0.44),
    SvgPathCommand::Close,
    SvgPathCommand::Move(0.10, 0.47),
    SvgPathCommand::Line(0.90, 0.47),
    SvgPathCommand::Line(0.84, 0.84),
    SvgPathCommand::Quad(0.83, 0.90, 0.76, 0.90),
    SvgPathCommand::Line(0.20, 0.90),
    SvgPathCommand::Quad(0.14, 0.90, 0.12, 0.84),
    SvgPathCommand::Close,
];

/// A document outline with a folded top-right corner. The inner contour is
/// wound in the opposite direction so the fill renderer cuts out the page.
pub(super) const FILES_DOCUMENT_ICON: &[SvgPathCommand] = &[
    SvgPathCommand::Move(0.24, 0.08),
    SvgPathCommand::Line(0.61, 0.08),
    SvgPathCommand::Line(0.82, 0.29),
    SvgPathCommand::Line(0.82, 0.85),
    SvgPathCommand::Quad(0.82, 0.92, 0.75, 0.92),
    SvgPathCommand::Line(0.25, 0.92),
    SvgPathCommand::Quad(0.18, 0.92, 0.18, 0.85),
    SvgPathCommand::Line(0.18, 0.15),
    SvgPathCommand::Quad(0.18, 0.08, 0.25, 0.08),
    SvgPathCommand::Close,
    SvgPathCommand::Move(0.27, 0.16),
    SvgPathCommand::Line(0.27, 0.82),
    SvgPathCommand::Quad(0.27, 0.86, 0.31, 0.86),
    SvgPathCommand::Line(0.69, 0.86),
    SvgPathCommand::Quad(0.74, 0.86, 0.74, 0.82),
    SvgPathCommand::Line(0.74, 0.32),
    SvgPathCommand::Line(0.58, 0.16),
    SvgPathCommand::Close,
];

pub(super) const WORKSPACE_ICON: &[&[(f32, f32)]] = &[&[
    (0.8499, 0.4167),
    (0.8576, 0.4187),
    (0.8635, 0.4240),
    (0.8663, 0.4315),
    (0.8653, 0.4393),
    (0.7413, 0.7533),
    (0.7322, 0.7710),
    (0.7198, 0.7865),
    (0.7045, 0.7993),
    (0.6871, 0.8088),
    (0.6681, 0.8147),
    (0.6483, 0.8166),
    (0.1667, 0.8166),
    (0.1518, 0.8150),
    (0.1251, 0.8021),
    (0.1066, 0.7789),
    (0.1000, 0.7500),
    (0.1000, 0.2500),
    (0.1066, 0.2211),
    (0.1145, 0.2085),
    (0.1377, 0.1900),
    (0.1667, 0.1834),
    (0.3390, 0.1834),
    (0.3563, 0.1856),
    (0.3797, 0.1972),
    (0.4539, 0.2697),
    (0.4689, 0.2783),
    (0.4856, 0.2828),
    (0.8833, 0.2833),
    (0.8941, 0.2873),
    (0.8998, 0.2973),
    (0.8875, 0.3416),
    (0.8765, 0.3497),
    (0.3560, 0.3500),
    (0.3302, 0.3552),
    (0.3185, 0.3615),
    (0.3084, 0.3700),
    (0.2940, 0.3920),
    (0.1690, 0.7043),
    (0.1668, 0.7201),
    (0.1686, 0.7280),
    (0.1775, 0.7413),
    (0.1915, 0.7489),
    (0.1995, 0.7500),
    (0.2150, 0.7464),
    (0.2271, 0.7360),
    (0.2310, 0.7290),
    (0.3476, 0.4377),
    (0.3548, 0.4267),
    (0.3655, 0.4193),
    (0.3783, 0.4167),
]];

pub(super) const SPLIT_ROW_ICON: &[&[(f32, f32)]] = &[
    &[
        (0.2365, 0.9000),
        (0.7827, 0.8993),
        (0.8307, 0.8889),
        (0.8556, 0.8752),
        (0.8751, 0.8559),
        (0.8889, 0.8311),
        (0.8993, 0.7838),
        (0.9000, 0.2347),
        (0.8972, 0.1990),
        (0.8889, 0.1688),
        (0.8751, 0.1441),
        (0.8556, 0.1248),
        (0.8307, 0.1110),
        (0.8161, 0.1062),
        (0.7827, 0.1007),
        (0.2365, 0.1000),
        (0.2004, 0.1027),
        (0.1699, 0.1110),
        (0.1448, 0.1247),
        (0.1253, 0.1439),
        (0.1113, 0.1687),
        (0.1063, 0.1831),
        (0.1000, 0.2347),
        (0.1000, 0.7653),
        (0.1028, 0.8011),
        (0.1176, 0.8444),
        (0.1253, 0.8561),
        (0.1448, 0.8753),
        (0.1567, 0.8829),
        (0.1845, 0.8938),
    ],
    &[
        (0.2378, 0.8300),
        (0.2053, 0.8244),
        (0.1876, 0.8129),
        (0.1758, 0.7951),
        (0.1703, 0.7711),
        (0.1700, 0.2382),
        (0.1733, 0.2122),
        (0.1791, 0.1983),
        (0.1876, 0.1872),
        (0.1988, 0.1788),
        (0.2203, 0.1714),
        (0.4637, 0.1700),
        (0.4637, 0.8300),
    ],
    &[
        (0.7627, 0.1700),
        (0.7948, 0.1756),
        (0.8125, 0.1871),
        (0.8242, 0.2049),
        (0.8297, 0.2289),
        (0.8300, 0.7618),
        (0.8267, 0.7878),
        (0.8210, 0.8017),
        (0.8125, 0.8128),
        (0.8014, 0.8212),
        (0.7800, 0.8286),
        (0.5367, 0.8300),
        (0.5367, 0.1700),
    ],
];

pub(super) const SPLIT_COLUMN_ICON: &[&[(f32, f32)]] = &[
    &[
        (0.2365, 0.9000),
        (0.7827, 0.8993),
        (0.8307, 0.8889),
        (0.8556, 0.8752),
        (0.8751, 0.8559),
        (0.8889, 0.8311),
        (0.8993, 0.7838),
        (0.9000, 0.2347),
        (0.8972, 0.1990),
        (0.8889, 0.1688),
        (0.8751, 0.1441),
        (0.8556, 0.1248),
        (0.8307, 0.1110),
        (0.8161, 0.1062),
        (0.7827, 0.1007),
        (0.2365, 0.1000),
        (0.2004, 0.1027),
        (0.1699, 0.1110),
        (0.1448, 0.1247),
        (0.1253, 0.1439),
        (0.1113, 0.1687),
        (0.1063, 0.1831),
        (0.1000, 0.2347),
        (0.1000, 0.7653),
        (0.1028, 0.8011),
        (0.1176, 0.8444),
        (0.1253, 0.8561),
        (0.1448, 0.8753),
        (0.1567, 0.8829),
        (0.1845, 0.8938),
    ],
    &[
        (0.1700, 0.2382),
        (0.1733, 0.2122),
        (0.1830, 0.1924),
        (0.1988, 0.1788),
        (0.2288, 0.1703),
        (0.7627, 0.1700),
        (0.7877, 0.1732),
        (0.8073, 0.1826),
        (0.8171, 0.1924),
        (0.8242, 0.2049),
        (0.8286, 0.2202),
        (0.8301, 0.4629),
        (0.1700, 0.4629),
    ],
    &[
        (0.2378, 0.8300),
        (0.2125, 0.8268),
        (0.1928, 0.8174),
        (0.1791, 0.8017),
        (0.1733, 0.7878),
        (0.1700, 0.7618),
        (0.1700, 0.5359),
        (0.8300, 0.5359),
        (0.8297, 0.7711),
        (0.8210, 0.8017),
        (0.8125, 0.8128),
        (0.8014, 0.8212),
        (0.7877, 0.8268),
        (0.7627, 0.8300),
    ],
];

pub(super) const ZOOM_OUT_ICON: &[&[(f32, f32)]] = &[
    &[
        (0.1000, 0.3800),
        (0.1017, 0.2181),
        (0.1153, 0.1764),
        (0.1410, 0.1410),
        (0.1764, 0.1153),
        (0.2181, 0.1017),
        (0.3800, 0.1000),
        (0.3800, 0.1850),
        (0.2400, 0.1850),
        (0.2230, 0.1877),
        (0.2077, 0.1955),
        (0.1910, 0.2150),
        (0.1857, 0.2314),
        (0.1850, 0.3800),
    ],
    &[
        (0.8150, 0.3800),
        (0.8150, 0.2400),
        (0.8123, 0.2230),
        (0.8045, 0.2077),
        (0.7923, 0.1955),
        (0.7686, 0.1857),
        (0.6200, 0.1850),
        (0.6200, 0.1000),
        (0.7819, 0.1017),
        (0.8033, 0.1069),
        (0.8423, 0.1267),
        (0.8733, 0.1577),
        (0.8847, 0.1764),
        (0.8983, 0.2181),
        (0.9000, 0.3800),
    ],
    &[
        (0.1850, 0.6200),
        (0.1850, 0.7600),
        (0.1877, 0.7770),
        (0.1955, 0.7923),
        (0.2150, 0.8090),
        (0.2314, 0.8143),
        (0.3800, 0.8150),
        (0.3800, 0.9000),
        (0.2181, 0.8983),
        (0.1764, 0.8847),
        (0.1410, 0.8590),
        (0.1267, 0.8423),
        (0.1069, 0.8033),
        (0.1017, 0.7819),
        (0.1000, 0.6200),
    ],
    &[
        (0.9000, 0.6200),
        (0.8983, 0.7819),
        (0.8847, 0.8236),
        (0.8590, 0.8590),
        (0.8236, 0.8847),
        (0.7819, 0.8983),
        (0.6200, 0.9000),
        (0.6200, 0.8150),
        (0.7600, 0.8150),
        (0.7770, 0.8123),
        (0.7923, 0.8045),
        (0.8090, 0.7850),
        (0.8143, 0.7686),
        (0.8150, 0.6200),
    ],
];

pub(super) const ZOOM_IN_ICON: &[&[(f32, f32)]] = &[
    &[
        (0.3800, 0.1000),
        (0.3783, 0.2619),
        (0.3647, 0.3036),
        (0.3390, 0.3390),
        (0.3036, 0.3647),
        (0.2619, 0.3783),
        (0.1000, 0.3800),
        (0.1000, 0.2950),
        (0.2400, 0.2950),
        (0.2570, 0.2923),
        (0.2723, 0.2845),
        (0.2845, 0.2723),
        (0.2943, 0.2486),
        (0.2950, 0.1000),
    ],
    &[
        (0.7050, 0.1000),
        (0.7050, 0.2400),
        (0.7077, 0.2570),
        (0.7155, 0.2723),
        (0.7277, 0.2845),
        (0.7514, 0.2943),
        (0.9000, 0.2950),
        (0.9000, 0.3800),
        (0.7381, 0.3783),
        (0.7167, 0.3731),
        (0.6777, 0.3533),
        (0.6467, 0.3223),
        (0.6269, 0.2833),
        (0.6217, 0.2619),
        (0.6200, 0.1000),
    ],
    &[
        (0.2950, 0.9000),
        (0.2950, 0.7600),
        (0.2923, 0.7430),
        (0.2845, 0.7277),
        (0.2723, 0.7155),
        (0.2486, 0.7057),
        (0.1000, 0.7050),
        (0.1000, 0.6200),
        (0.2619, 0.6217),
        (0.2833, 0.6269),
        (0.3223, 0.6467),
        (0.3533, 0.6777),
        (0.3731, 0.7167),
        (0.3783, 0.7381),
        (0.3800, 0.9000),
    ],
    &[
        (0.6200, 0.9000),
        (0.6217, 0.7381),
        (0.6353, 0.6964),
        (0.6610, 0.6610),
        (0.6964, 0.6353),
        (0.7381, 0.6217),
        (0.9000, 0.6200),
        (0.9000, 0.7050),
        (0.7600, 0.7050),
        (0.7430, 0.7077),
        (0.7277, 0.7155),
        (0.7155, 0.7277),
        (0.7057, 0.7514),
        (0.7050, 0.9000),
    ],
];

/// Paint one of the header glyphs at a fixed 14 px box, centred by the caller.
pub(super) fn pane_icon(
    subpaths: &'static [&'static [(f32, f32)]],
    color: u32,
) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let origin = bounds.origin;
            let width: f32 = bounds.size.width.into();
            let height: f32 = bounds.size.height.into();
            let mut path = gpui::PathBuilder::fill();
            for subpath in subpaths {
                for (index, (x, y)) in subpath.iter().enumerate() {
                    let at = gpui::point(origin.x + px(*x * width), origin.y + px(*y * height));
                    if index == 0 {
                        path.move_to(at);
                    } else {
                        path.line_to(at);
                    }
                }
                path.close();
            }
            if let Ok(path) = path.build() {
                window.paint_path(path, rgb(color));
            }
        },
    )
    .size(px(14.0))
}

pub(super) fn svg_path_icon(
    commands: &'static [SvgPathCommand],
    color: u32,
    size: f32,
) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let origin = bounds.origin;
            let width: f32 = bounds.size.width.into();
            let height: f32 = bounds.size.height.into();
            let at =
                |x: f32, y: f32| gpui::point(origin.x + px(x * width), origin.y + px(y * height));
            let mut path = gpui::PathBuilder::fill();
            for command in commands {
                match *command {
                    SvgPathCommand::Move(x, y) => path.move_to(at(x, y)),
                    SvgPathCommand::Line(x, y) => path.line_to(at(x, y)),
                    SvgPathCommand::Quad(cx, cy, x, y) => {
                        path.curve_to(at(x, y), at(cx, cy));
                    }
                    SvgPathCommand::Cubic(c1x, c1y, c2x, c2y, x, y) => {
                        path.cubic_bezier_to(at(x, y), at(c1x, c1y), at(c2x, c2y));
                    }
                    SvgPathCommand::Arc(radius_x, radius_y, rotation, large_arc, sweep, x, y) => {
                        path.arc_to(
                            gpui::point(px(radius_x * width), px(radius_y * height)),
                            px(rotation),
                            large_arc,
                            sweep,
                            at(x, y),
                        )
                    }
                    SvgPathCommand::Close => path.close(),
                }
            }
            if let Ok(path) = path.build() {
                window.paint_path(path, rgb(color));
            }
        },
    )
    .size(px(size))
}
