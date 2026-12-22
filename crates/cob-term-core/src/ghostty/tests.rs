//! Contract tests for the libghostty-vt backend.
//!
//! Reflow, pull and top-anchor expectations are covered in
//! `docs/LIBGHOSTTY-VT.md`.

use super::*;

#[test]
fn basic_output() {
    let mut term = Terminal::new(40, 10, 1000);
    term.feed(b"hello\r\nworld");
    let frame = term.frame();
    assert_eq!(frame.row_text(0).trim_end(), "hello");
    assert_eq!(frame.row_text(1).trim_end(), "world");
    assert_eq!(frame.cursor.row, 1);
    assert_eq!(frame.cursor.col, 5);
}

#[test]
fn frame_marks_only_soft_wrapped_rows() {
    let mut term = Terminal::new(10, 4, 100);
    term.feed(b"abcdefghijklmno\r\nnext");
    let frame = term.frame();
    assert!(
        frame.row_wraps(0),
        "the first ten columns continue on row 1"
    );
    assert!(
        !frame.row_wraps(1),
        "the explicit CRLF is a hard line break"
    );
    assert!(!frame.row_wraps(2));
}

#[test]
fn dim_inverse_and_hidden_paint_from_resolved_colors() {
    let mut term = Terminal::new(10, 2, 10);
    term.feed(b"\x1b[2;7mX\x1b[0m ");
    let frame = term.frame();
    let inverse = frame.cell(0, 0).expect("cell").clone();
    assert_eq!(inverse.ch, 'X');
    assert_ne!(inverse.fg, inverse.bg, "inverse must swap fg and bg");

    term.feed(b"\x1b[8mY");
    let frame = term.frame();
    let hidden = frame.cell(0, 2).expect("cell").clone();
    assert_eq!(hidden.ch, 'Y');
    assert_eq!(hidden.fg, hidden.bg, "a hidden cell paints its background");
}

#[test]
fn default_background_cells_are_marked() {
    let mut term = Terminal::new(10, 2, 10);
    term.feed(b"A\x1b[41mB\x1b[49mC\x1b[7mD");
    let frame = term.frame();
    assert!(frame.cells[0].bg_default, "plain output uses the pane base");
    assert!(!frame.cells[1].bg_default, "SGR 41 sets a real background");
    assert!(frame.cells[2].bg_default, "SGR 49 restores the default");
    assert!(!frame.cells[3].bg_default, "INVERSE paints the foreground");
}

#[test]
fn color_scheme_queries_follow_the_terminal_background() {
    let mut term = Terminal::new(20, 4, 100);
    assert_eq!(
        term.feed(b"\x1b[?996n").pty_write,
        b"\x1b[?997;1n",
        "the default palette is dark"
    );

    term.set_palette(Palette {
        background: Rgb::new(255, 255, 255),
        ..Palette::default()
    });
    assert_eq!(
        term.feed(b"\x1b[?996n").pty_write,
        b"\x1b[?997;2n",
        "a light background must report light"
    );
}

#[test]
fn scheme_mode_2031_controls_unsolicited_theme_reports() {
    let mut term = Terminal::new(20, 4, 100);
    assert!(
        term.color_scheme_report().is_none(),
        "a program that did not opt in must not receive reports"
    );

    term.feed(b"\x1b[?2031h");
    term.set_palette(Palette {
        background: Rgb::new(255, 255, 255),
        ..Palette::default()
    });
    assert_eq!(
        term.color_scheme_report().as_deref(),
        Some(b"\x1b[?997;2n".as_slice())
    );

    term.set_palette(Palette::default());
    assert_eq!(
        term.color_scheme_report().as_deref(),
        Some(b"\x1b[?997;1n".as_slice())
    );

    term.feed(b"\x1b[?2031l");
    assert!(
        term.color_scheme_report().is_none(),
        "disabling mode 2031 must stop unsolicited reports"
    );
}

/// Windows' console host reports PowerShell's line editor with the console's
/// legacy "grey on black" default attribute. A host that predates
/// microsoft/terminal#6698 renders that as an explicit ANSI black
/// background, and PSReadLine only re-sends the shortened line after
/// Backspace, so the cells it stopped covering kept the black band. With
/// `black_background_is_default` that background is the pane base again.
#[test]
fn powershell_legacy_default_background_does_not_paint_a_band() {
    // A prompt, five typed spaces, then one Backspace: the host repaints
    // the shorter line and leaves the last cell exactly as it was.
    let paint = concat!(
        "PS C:\\> ",
        "\x1b[40m     \x1b[0m",
        "\x1b[1;9H\x1b[40m    \x1b[0m",
        "\x1b[1;13H"
    )
    .as_bytes();

    let mut console = Terminal::new(20, 2, 10);
    console.feed(paint);
    let frame = console.frame();
    assert!(
        !frame.cells[8].bg_default,
        "the host really asked for ANSI black"
    );
    assert_eq!(frame.cells[8].bg, Palette::default().ansi[0]);

    let mut powershell = Terminal::new_with_options(
        20,
        2,
        10,
        crate::TerminalOptions {
            black_background_is_default: true,
            ..crate::TerminalOptions::default()
        },
    );
    powershell.feed(paint);
    let frame = powershell.frame();
    for col in 8..13 {
        assert!(
            frame.cells[col].bg_default,
            "column {col} must paint the pane base, not a black band"
        );
    }
}

#[test]
fn sgr_58_underline_colour_reaches_the_frame() {
    let mut term = Terminal::new(10, 2, 10);
    term.feed(b"\x1b[4;58:2::255:0:0mX");
    let frame = term.frame();
    assert!(frame.cells[0].style.underline);
    assert_eq!(
        frame.cells[0].style.underline_color,
        Some(Rgb::new(255, 0, 0))
    );
}

#[test]
fn a_cursor_on_a_wide_character_spacer_uses_the_glyph_column() {
    let mut term = Terminal::new(10, 3, 10);
    term.feed("中".as_bytes());
    term.feed(b"\x1b[1;2H");
    let frame = term.frame();
    assert!(frame.cells[0].wide, "{:?}", frame.cells[0]);
    assert!(frame.cells[1].spacer, "{:?}", frame.cells[1]);
    assert_eq!(frame.cursor.col, 0);
}

#[test]
fn osc8_hyperlinks_cover_only_the_span() {
    let mut term = Terminal::new(20, 2, 10);
    term.feed(b"\x1b]8;;https://example.com\x1b\\go\x1b]8;;\x1b\\ there");
    let frame = term.frame();
    assert_eq!(frame.hyperlink(0, 0), Some("https://example.com"));
    assert_eq!(frame.hyperlink(0, 1), Some("https://example.com"));
    assert_eq!(frame.hyperlink(0, 3), None);
    assert_eq!(frame.hyperlink(9, 0), None);
}

#[test]
fn osc52_stores_reach_the_clipboard_and_never_the_grid() {
    let mut term = Terminal::new(20, 3, 100);
    let output = term.feed(b"\x1b]52;c;aGVsbG8=\x07");
    assert_eq!(output.clipboard, vec!["hello".to_string()]);
    assert!(output.pty_write.is_empty(), "a store must not be answered");
    assert!(!term.frame().visible_text().contains("hello"));
}

#[test]
fn osc_titles_leave_the_grid_and_the_title_to_the_session_tracker() {
    let mut term = Terminal::new(30, 3, 100);
    let output = term.feed(b"\x1b]0;zero title\x07\x1b]2;window title\x07ok");
    assert!(output.pty_write.is_empty(), "a title set is not a query");
    assert!(output.clipboard.is_empty());
    let frame = term.frame();
    assert!(frame.visible_text().contains("ok"));
    assert!(!frame.visible_text().contains("title"));
}

#[test]
fn synchronized_output_freezes_the_published_picture() {
    let mut term = Terminal::new(20, 3, 100);
    assert!(!term.synchronized());
    term.feed(b"\x1b[?2026hhello");
    assert!(term.synchronized());
    // The kernel's grid already holds the new text; the host contract is that
    // the published picture stays at the pre-hold state.
    assert_eq!(term.frame().row_text(0).trim_end(), "");

    term.feed(b"\x1b[?2026l");
    assert!(!term.synchronized());
    assert_eq!(term.frame().row_text(0).trim_end(), "hello");
}

#[test]
fn expired_synchronized_update_is_released() {
    let mut term = Terminal::new(20, 3, 100);
    term.feed(b"\x1b[?2026hstalled");
    assert!(term.flush_sync_if_expired().is_none(), "too early");
    std::thread::sleep(Duration::from_millis(180));
    assert!(term.flush_sync_if_expired().is_some());
    assert!(!term.synchronized());
    assert_eq!(term.frame().row_text(0).trim_end(), "stalled");
}

#[test]
fn win32_input_mode_is_tracked() {
    let mut term = Terminal::new(20, 5, 100);
    assert!(!term.frame().modes.win32_input, "off by default");
    term.feed(b"\x1b[?9001h");
    assert!(
        term.frame().modes.win32_input,
        "DECSET 9001 asks for Win32 input records"
    );
    term.feed(b"\x1b[?9001l");
    assert!(!term.frame().modes.win32_input);
}

/// The frame's Kitty flags are the input encoder's switch: while they are
/// zero `encode_key` keeps the xterm bytes, and the first non-zero push hands
/// key encoding to the kernel encoder.
#[test]
fn kitty_keyboard_flags_reach_the_frame_and_switch_encoding() {
    use crate::{Key, Modifiers, encode_key};

    let mut term = Terminal::new(20, 5, 100);
    assert_eq!(term.frame().modes.kitty_keyboard, 0, "off by default");
    assert_eq!(
        encode_key(Key::Char('i'), Modifiers::ctrl(), term.frame().modes).unwrap(),
        [0x09]
    );

    term.feed(b"\x1b[>1u");
    let modes = term.frame().modes;
    assert_eq!(
        modes.kitty_keyboard, 1,
        "CSI > 1 u enables kitty disambiguation"
    );
    assert_eq!(
        encode_key(Key::Char('i'), Modifiers::ctrl(), modes).unwrap(),
        b"\x1b[105;5u"
    );

    term.feed(b"\x1b[<u");
    assert_eq!(term.frame().modes.kitty_keyboard, 0);
    assert_eq!(
        encode_key(Key::Char('i'), Modifiers::ctrl(), term.frame().modes).unwrap(),
        [0x09]
    );
}

#[test]
fn terminal_reports_cursor_position() {
    let mut term = Terminal::new(20, 5, 100);
    let output = term.feed(b"\x1b[6n");
    assert!(!output.pty_write.is_empty(), "DSR must be answered");
    assert!(output.pty_write.starts_with(b"\x1b["));
}

#[test]
fn scrolling_moves_the_viewport_through_history() {
    let mut term = Terminal::new(20, 3, 100);
    for line in 0..10 {
        term.feed(format!("line {line}\r\n").as_bytes());
    }
    assert_eq!(term.scroll_display_offset(), 0);

    term.scroll(2);
    let frame = term.frame();
    assert_eq!(frame.display_offset, 2);
    assert_eq!(frame.row_text(0).trim_end(), "line 6");
    assert_eq!(frame.row_text(2).trim_end(), "line 8");

    term.scroll(-1);
    assert_eq!(term.scroll_display_offset(), 1);
    term.scroll_to_bottom();
    assert_eq!(term.scroll_display_offset(), 0);
}

#[test]
fn scroll_to_targets_an_absolute_offset_and_clamps() {
    let mut term = Terminal::new(20, 3, 100);
    for line in 0..10 {
        term.feed(format!("line {line}\r\n").as_bytes());
    }
    let history = term.frame().history_size;
    assert!(history > 3);

    term.scroll_to(history / 2);
    assert_eq!(term.scroll_display_offset(), history / 2);

    term.scroll_to(history + 100);
    assert_eq!(term.scroll_display_offset(), history);

    term.scroll_to(0);
    assert_eq!(term.scroll_display_offset(), 0);
}

#[test]
fn search_reaches_scrollback_and_reports_columns() {
    let mut term = Terminal::new(20, 3, 100);
    term.feed(b"alpha needle\r\n");
    for _ in 0..6 {
        term.feed(b"filler\r\n");
    }
    term.feed(b"beta NEEDLE\r\n");
    let matches = term.search("needle", 10);
    assert_eq!(matches.len(), 2, "{matches:?}");
    assert!(matches[0].line < 0, "{matches:?}");
    assert_eq!(matches[0].start_col, 6);
    assert_eq!(matches[0].end_col, 11);
    assert_eq!(matches[1].start_col, 5);
    assert_eq!(matches[1].end_col, 10);
}

#[test]
fn search_caps_results_and_ignores_an_empty_query() {
    let mut term = Terminal::new(20, 4, 100);
    for _ in 0..20 {
        term.feed(b"hit\r\n");
    }
    assert_eq!(term.search("hit", 5).len(), 5);
    assert!(term.search("", 5).is_empty());
    assert!(term.search("hit", 0).is_empty());
}

#[test]
fn visible_lines_reads_the_live_screen_without_scrollback() {
    let mut term = Terminal::new(10, 4, 100);
    for i in 0..8 {
        term.feed(format!("L{i}\r\n").as_bytes());
    }
    assert_eq!(term.visible_lines(), ["L5", "L6", "L7", ""]);

    term.scroll(100);
    assert_eq!(term.visible_lines(), ["L5", "L6", "L7", ""]);
}

#[test]
fn visible_lines_into_keeps_spaces_between_words() {
    let mut term = Terminal::new(60, 2, 10);
    term.feed(
        "\u{2191}/\u{2193} to navigate \u{b7} enter to select \u{b7} esc to cancel".as_bytes(),
    );
    let mut lines = Vec::new();
    term.visible_lines_into(&mut lines);
    assert_eq!(
        lines[0],
        "\u{2191}/\u{2193} to navigate \u{b7} enter to select \u{b7} esc to cancel"
    );
}

#[test]
fn visible_lines_into_reuses_the_row_buffers() {
    let mut term = Terminal::new(20, 3, 100);
    term.feed(b"one\r\ntwo\r\nthree");
    let mut lines = Vec::new();
    term.visible_lines_into(&mut lines);
    assert_eq!(lines, ["one", "two", "three"]);
    let pointers: Vec<*const u8> = lines.iter().map(|line| line.as_ptr()).collect();

    term.feed(b"\r\x1b[2Kshort");
    term.visible_lines_into(&mut lines);
    assert_eq!(lines, ["one", "two", "short"]);
    assert_eq!(
        lines.iter().map(|line| line.as_ptr()).collect::<Vec<_>>(),
        pointers,
        "the row Strings must be reused, not reallocated"
    );
}

#[test]
fn a_custom_palette_reaches_every_frame_cell() {
    let mut term = Terminal::new(20, 2, 10);
    let before = term.frame().generation;
    let mut palette = Palette {
        foreground: Rgb::new(1, 2, 3),
        background: Rgb::new(4, 5, 6),
        ..Palette::default()
    };
    palette.ansi[1] = Rgb::new(200, 0, 0);
    palette.ansi[9] = Rgb::new(255, 128, 0);
    term.set_palette(palette);
    assert!(term.frame().generation > before);

    term.feed(b"\x1b[31mR\x1b[1;31mB\x1b[0mD");
    let frame = term.frame();
    assert_eq!(frame.cells[0].ch, 'R');
    assert_eq!(frame.cells[0].fg, Rgb::new(200, 0, 0));
    assert_eq!(frame.cells[1].fg, Rgb::new(255, 128, 0));
    assert_eq!(frame.cells[2].fg, Rgb::new(1, 2, 3));
    assert!(
        frame.cells.iter().all(|cell| cell.bg == Rgb::new(4, 5, 6)),
        "a cell kept the previous background"
    );
}

#[test]
fn size_queries_report_the_painted_cell_metrics() {
    let mut term = Terminal::new(80, 24, 100);
    term.set_cell_size(9, 18);
    let output = term.feed(b"\x1b[14t\x1b[16t");
    let text = String::from_utf8_lossy(&output.pty_write);
    assert!(text.contains("\x1b[4;432;720t"), "CSI 14 t: {text:?}");
    assert!(text.contains("\x1b[6;18;9t"), "CSI 16 t: {text:?}");
}

#[test]
fn dump_reads_scrollback_and_the_screen_exactly_once() {
    let mut term = Terminal::new(20, 3, 100);
    for line in 0..8 {
        term.feed(format!("line {line}\r\n").as_bytes());
    }
    let dump = term.dump();
    for line in 0..8 {
        let needle = format!("line {line}");
        assert_eq!(dump.matches(&needle).count(), 1, "{needle} in {dump:?}");
    }
}

#[test]
fn reflow_keeps_content_exactly_once() {
    let mut term = Terminal::new(80, 24, 5000);
    for i in 0..300 {
        let mut line = format!("#{i:04}#");
        line.push_str("\r\n");
        term.feed(line.as_bytes());
    }
    assert!(term.resize(31, 24));
    assert!(term.resize(120, 30));
    assert!(term.resize(72, 18));

    let dump = term.dump();
    for i in 0..300 {
        let needle = format!("#{i:04}#");
        assert_eq!(
            dump.matches(&needle).count(),
            1,
            "{needle} duplicated or missing"
        );
    }
}

#[test]
fn interleaved_resize_during_flood_never_duplicates() {
    let mut term = Terminal::new(90, 26, 5000);
    let widths = [47u16, 120, 33, 100, 61, 140, 72, 90];
    for (i, width) in widths.iter().enumerate() {
        for line in 0..80 {
            let id = i * 80 + line;
            let mut text = format!("#{id:04}#");
            text.push_str("\r\n");
            term.feed(text.as_bytes());
        }
        assert!(term.resize(*width, 26));
    }

    let dump = term.dump();
    for i in 0..(widths.len() * 80) {
        let needle = format!("#{i:04}#");
        assert_eq!(
            dump.matches(&needle).count(),
            1,
            "{needle} duplicated or missing"
        );
    }
}

#[test]
fn search_reports_a_match_that_spans_a_soft_wrap() {
    let mut term = Terminal::new(5, 4, 100);
    term.feed(b"abcdefghij");
    let matches = term.search("defg", 10);
    assert_eq!(matches.len(), 1, "{matches:?}");
    let hit = matches[0];
    assert_eq!((hit.line, hit.start_col), (0, 3));
    assert_eq!(
        (hit.end_line, hit.end_col),
        (1, 1),
        "the wrapped tail must not be truncated to the first row's last column"
    );
}

#[test]
fn search_folds_non_ascii_case_with_query_variants() {
    let mut term = Terminal::new(20, 3, 100);
    term.feed("École\r\nécole\r\n".as_bytes());
    let lower = term.search("école", 10);
    assert_eq!(lower.len(), 2, "{lower:?}");
    assert!(
        lower[0].line <= lower[1].line,
        "matches stay oldest first: {lower:?}"
    );
    let upper = term.search("ÉCOLE", 10);
    assert_eq!(upper.len(), 2, "{upper:?}");
}

/// The identity a program probes must not drift with a vendor upgrade.
///
/// libghostty-vt answers DA1 as VT220 + ANSI color (`?62;22`). Keeping its more
/// capable response is deliberate -- apps that gate colour on DA1 keep it --
/// and this test makes a future default change fail loudly instead of silently
/// changing identity.
#[test]
fn device_attribute_identity_is_pinned() {
    let mut term = Terminal::new(20, 5, 100);
    assert_eq!(term.feed(b"\x1b[c").pty_write, b"\x1b[?62;22c", "DA1");
    assert_eq!(term.feed(b"\x1b[>c").pty_write, b"\x1b[>1;0;0c", "DA2");
    assert_eq!(
        term.feed(b"\x1b[=c").pty_write,
        b"\x1bP!|00000000\x1b\\",
        "DA3"
    );
    assert_eq!(
        term.feed(b"\x1b[>q").pty_write,
        b"\x1bP>|CobDeck\x1b\\",
        "XTVERSION"
    );
}

/// Kitty graphics stay enabled so clients get an explicit answer, but CobDeck
/// does not paint images yet: the reply is `OK` and the picture is blank.
///
/// The alternatives are worse: with `storage limit = 0` the kernel stays
/// silent and clients wait for their timeout, and a tiny limit answers a
/// misleading `ENOMEM`. This test pins the current contract so a vendor
/// upgrade (or a later renderer) is a deliberate change.
#[test]
fn kitty_graphics_answer_ok_without_rendering() {
    let mut term = Terminal::new(20, 5, 100);
    let out = term.feed(b"\x1b_Gi=2,f=24,s=1,v=1,a=T;AAAA\x1b\\");
    assert_eq!(out.pty_write, b"\x1b_Gi=2;OK\x1b\\");
    // No grid content appears where the image would be.
    assert_eq!(term.frame().row_text(0).trim_end(), "");
}

/// DEC 2027 is on by default, so a ZWJ sequence is one grapheme cell and the
/// whole cluster survives into the frame (a fixed two-char tail used to cut a
/// family emoji to three codepoints).
#[test]
fn a_zwj_emoji_family_stays_in_one_cell() {
    let mut term = Terminal::new(10, 3, 100);
    term.feed("👨‍👩‍👧‍👦".as_bytes());
    let frame = term.frame();
    let cell = frame.cell(0, 0).expect("cell");
    assert_eq!(cell.ch, '👨');
    assert_eq!(cell.zero.len(), 6, "cluster tail: {:?}", cell.text());
    assert_eq!(cell.text(), "👨‍👩‍👧‍👦");
    assert!(cell.wide, "a ZWJ family paints as a double-width glyph");
    assert!(frame.cell(0, 1).expect("spacer").spacer);
}

/// `ACTIVE_SCREEN` writes a four-byte C enum. Reading it into a `bool` let
/// the library overwrite three neighbouring stack bytes, so `mouse_mode` and
/// `alternate_screen` came back as garbage: Codex enables `?1003;1006h`, yet
/// the wheel fell through to the alternate-screen Up/Down path.
#[test]
fn mouse_reporting_and_the_active_screen_are_reported_together() {
    let mut term = Terminal::new(20, 5, 100);
    term.feed(b"[?1049h[?1003;1006h");
    let modes = term.modes();
    assert!(modes.mouse_reporting(), "{modes:?}");
    assert!(modes.sgr_mouse, "{modes:?}");
    assert!(modes.alternate_screen, "{modes:?}");

    // Leaving the alternate screen clears only the screen.
    term.feed(b"[?1049l");
    let modes = term.modes();
    assert!(!modes.alternate_screen, "{modes:?}");
    assert!(modes.mouse_reporting(), "{modes:?}");
    assert!(modes.sgr_mouse, "{modes:?}");
}

#[test]
fn frame_cells_record_which_colours_are_baked_into_output() {
    let mut term = Terminal::new(20, 2, 100);
    let palette = *term.palette();
    term.feed(
        b"\x1b[31mA\x1b[0m\x1b[38;2;10;20;30mB\x1b[0m\x1b[38;5;208mC\x1b[0m\
          \x1b[48;2;40;50;60mD\x1b[0m\x1b[48;5;236mE\x1b[0m\x1b[38;5;3mF\x1b[0m",
    );
    let frame = term.frame();
    let cell = |col: usize| frame.cell(0, col).expect("cell").clone();

    let ansi = cell(0);
    assert_eq!(ansi.fg, palette.ansi[1]);
    assert!(!ansi.fg_cached, "ANSI 0-15 follows the active palette");
    assert!(ansi.bg_default);

    let truecolour = cell(1);
    assert_eq!(truecolour.fg, Rgb::new(10, 20, 30));
    assert!(truecolour.fg_cached, "truecolour is fixed until remapped");

    let indexed = cell(2);
    assert_eq!(indexed.fg, palette.indexed(208));
    assert!(indexed.fg_cached, "256-colour table entries are fixed");

    let bg_truecolour = cell(3);
    assert_eq!(bg_truecolour.bg, Rgb::new(40, 50, 60));
    assert!(bg_truecolour.bg_cached);
    assert!(!bg_truecolour.bg_default);

    let bg_indexed = cell(4);
    assert_eq!(bg_indexed.bg, palette.indexed(236));
    assert!(bg_indexed.bg_cached);
    assert!(!bg_indexed.bg_default);

    let ansi_low_index = cell(5);
    assert_eq!(ansi_low_index.fg, palette.ansi[3]);
    assert!(!ansi_low_index.fg_cached);
}

#[test]
fn folded_style_flags_keep_colour_origin_on_the_visible_fields() {
    let mut term = Terminal::new(30, 1, 100);
    let palette = *term.palette();
    term.feed(
        b"\x1b[7mA\x1b[0m\x1b[8mB\x1b[0m\x1b[2mC\x1b[0m\
          \x1b[38;2;1;2;3;7mD\x1b[0m\x1b[38;2;1;2;3;2mE\x1b[0m\
          \x1b[4;58:5:2mF\x1b[0m\x1b[4;58:5:208mG\x1b[0m",
    );
    let frame = term.frame();
    let cell = |col: usize| frame.cell(0, col).expect("cell").clone();

    // INVERSE with default colours: both colours follow the new palette.
    let inverse = cell(0);
    assert_eq!(inverse.fg, palette.background);
    assert_eq!(inverse.bg, palette.foreground);
    assert!(!inverse.fg_cached && !inverse.bg_cached);
    assert!(!inverse.bg_default);

    // HIDDEN with default colours stays invisible after a theme switch.
    let hidden = cell(1);
    assert_eq!(hidden.fg, palette.background);
    assert_eq!(hidden.bg, palette.background);
    assert!(!hidden.fg_cached && !hidden.bg_cached);

    // FAINT on a default foreground is resolved from the target palette.
    let faint = cell(2);
    assert_eq!(faint.fg, palette.foreground.mix(palette.background, 0.35));
    assert!(!faint.fg_cached);

    // INVERSE with a baked foreground swaps the origin with the colours.
    let inverse_fixed = cell(3);
    assert_eq!(inverse_fixed.fg, palette.background);
    assert_eq!(inverse_fixed.bg, Rgb::new(1, 2, 3));
    assert!(!inverse_fixed.fg_cached);
    assert!(inverse_fixed.bg_cached);

    // FAINT keeps the baked origin of the foreground it dimmed.
    let faint_fixed = cell(4);
    assert_eq!(
        faint_fixed.fg,
        Rgb::new(1, 2, 3).mix(palette.background, 0.35)
    );
    assert!(faint_fixed.fg_cached);

    let underline_ansi = cell(5);
    assert_eq!(underline_ansi.style.underline_color, Some(palette.ansi[2]));
    assert!(!underline_ansi.style.underline_color_cached);

    let underline_fixed = cell(6);
    assert_eq!(
        underline_fixed.style.underline_color,
        Some(palette.indexed(208))
    );
    assert!(underline_fixed.style.underline_color_cached);
}
