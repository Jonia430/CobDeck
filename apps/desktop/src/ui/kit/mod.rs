//! Shared interaction components: rows, buttons, sliders, overlays, tabs and
//! surfaces.
//!
//! `ui/text_field.rs` and `ui/terminal.rs` already prove the "one widget, one
//! implementation" rule. This module extends it to the components every panel
//! was re-implementing: a list row, a button, an icon action, a toggle, an
//! overlay layer and a tab. Feature modules pass semantic inputs (state, tone,
//! label, callbacks); the kit computes hover/selected/pressed/disabled colours,
//! indentation and cursor, so a visual change is one edit here.
//!
//! Rules:
//! - kit reads only [`ThemeSnapshot`](crate::theme::ThemeSnapshot) and
//!   `cob_theme::Tone`; it never sees feature data types;
//! - `.hover(`, `.cursor_pointer()` and selected backgrounds live here and in
//!   `ui/text_field.rs`/`ui/terminal*.rs` — never in `app/**`
//!   (enforced by the `interaction_styling_lives_in_kit` audit test);
//! - a hover/selection fill comes from [`fill`], so the frosted window paints
//!   it as a translucent wash and the solid one as the palette colour;
//! - keyboard semantics for lists are `row::classify_key`/`row::step`, so
//!   Enter and the arrow keys mean the same thing in every list.

pub mod button;
pub mod fill;
pub mod find_bar;
pub mod overlay;
pub mod row;
pub mod select;
pub mod slider;
pub mod splitter;
pub mod surface;
pub mod tabs;

pub use button::{
    ButtonKind, ButtonSize, button, caption_button, field_trigger, icon_button, icon_toggle,
    option_button, rail_button, toggle, toggle_disabled, toolbar_button, window_control_button,
};
pub use find_bar::{FindAction, FindBar, FindNav, find_bar};
pub use overlay::{backdrop, centered, fade_body, hit_layer, is_dismiss_key, top_center};
pub use row::{
    ActionTone, ROW_HEIGHT, RowKey, RowModifiers, RowNav, RowProps, RowState, RowText,
    RowTransition, classify_key, disclosure, row, row_action, text_action,
};
pub use select::{SelectOption, select_menu, select_option, select_trigger};
pub use slider::slider;
pub use splitter::{hline, vline};
pub use surface::{card, menu_surface, palette};
pub use tabs::{editor_tab, editor_tab_label, tab_close, zoom_marker};
