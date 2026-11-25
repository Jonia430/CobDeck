/// A UI size written for the default 16 px rem base, as a rem length so it
/// follows the interface font scale (`AppSettings::ui_font_size`). Prefer this
/// over `px()` for text sizes in code that has no `Window`; `px()` never
/// scales. At the default UI font size the result is exactly `base` pixels.
pub fn ui_size(base: f32) -> gpui::Rems {
    gpui::rems(base / cob_config::UI_REM_BASE)
}

pub mod kit;
pub mod material;
pub mod motion;
pub mod rem_scope;
pub mod scrollbar;
pub mod status_mark;
pub mod terminal;
pub mod terminal_view;
pub mod text_field;
pub mod tooltip;
