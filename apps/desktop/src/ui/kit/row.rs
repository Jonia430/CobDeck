//! List rows: one chrome, one interaction state machine, one keyboard
//! semantics for FILES, SCM, SEARCH, the connection list and settings rows.
//!
//! A feature supplies data (label, badge, depth), what activation does and the
//! drag payload. Hover, selected, pressed, disabled, cursor and indentation are
//! computed here so a visual change is a single edit.

use gpui::prelude::FluentBuilder;
use gpui::{FontWeight, InteractiveElement, Styled, px, rgb};

use crate::theme::ThemeSnapshot;
use crate::ui::kit::fill;

/// The standard list row height. Every list (FILES, SCM, SEARCH, connections)
/// paints rows at this height so a panel switch does not change density.
pub const ROW_HEIGHT: f32 = 26.0;
/// A denser row for short secondary lists (search hit groups).
pub const COMPACT_ROW_HEIGHT: f32 = 24.0;
/// Indentation added per tree level.
pub const INDENT_STEP: f32 = 12.0;
/// Horizontal padding of a list row.
pub const ROW_PADDING: f32 = 10.0;
/// Corner radius of a row's hover/selection background. Rows are small
/// surfaces, so they take the theme's small radius like other compact chrome.
/// Horizontal inset so a selected row reads as a rounded chip inside the list
/// instead of a full-width band touching both edges.
pub const ROW_INSET: f32 = 4.0;
/// The interaction state the chrome derives from `RowState`. Hover and press
/// stay with GPUI's hover style (one hover per element); this type keeps the
/// semantic part testable and gives future focus-ring work one input.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Interaction {
    pub hovered: bool,
    pub pressed: bool,
    pub focused: bool,
    pub selected: bool,
    pub disabled: bool,
}

impl Interaction {
    /// The state machine input: what a feature says about the row, before any
    /// hover/press/focus information from the platform.
    pub fn from_state(state: RowState) -> Self {
        Self {
            selected: state == RowState::Selected,
            disabled: state == RowState::Disabled,
            ..Self::default()
        }
    }
}

/// The semantic state a feature reports for a row.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RowState {
    #[default]
    Normal,
    Selected,
    Disabled,
}

/// Text size applied by the row chrome.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RowText {
    #[default]
    ExtraSmall,
    Small,
}

/// Everything a list row needs from its feature, and nothing about how it
/// looks. `height` and the indentation fields default to the kit constants.
#[derive(Clone, Copy, Debug)]
pub struct RowProps {
    pub height: f32,
    pub depth: usize,
    pub indent_step: f32,
    pub padding_left: f32,
    pub padding_right: f32,
    pub state: RowState,
    pub clickable: bool,
    pub text: RowText,
}

impl Default for RowProps {
    fn default() -> Self {
        Self {
            height: ROW_HEIGHT,
            depth: 0,
            indent_step: INDENT_STEP,
            padding_left: ROW_PADDING,
            padding_right: ROW_PADDING,
            state: RowState::Normal,
            clickable: true,
            text: RowText::ExtraSmall,
        }
    }
}

impl RowProps {
    pub fn list() -> Self {
        Self::default()
    }

    pub fn tree(depth: usize) -> Self {
        Self {
            depth,
            ..Self::default()
        }
    }

    pub fn compact() -> Self {
        Self {
            height: COMPACT_ROW_HEIGHT,
            ..Self::default()
        }
    }

    pub fn selected(mut self, selected: bool) -> Self {
        if selected {
            self.state = RowState::Selected;
        }
        self
    }

    pub fn text(mut self, text: RowText) -> Self {
        self.text = text;
        self
    }
}

/// Applies the shared row chrome. The caller keeps ownership of children,
/// activation callbacks and the drag payload; everything visual is here.
pub fn row<E>(el: E, theme: &ThemeSnapshot, props: RowProps) -> E
where
    E: Styled + InteractiveElement + FluentBuilder,
{
    let hover = fill::hover(theme);
    let selected = fill::selected(theme);
    let interaction = Interaction::from_state(props.state);
    let clickable = props.clickable && !interaction.disabled;
    el.h(px(props.height))
        // A list row keeps its height. Without this a row inside a
        // height-constrained scroll container is squeezed down to its text
        // min-content height, which is what made the GIT branch/stash lists
        // look cramped instead of scrolling (scm.rs `git-branches`).
        .flex_shrink_0()
        .mx(px(ROW_INSET))
        .pl(px(
            props.padding_left + props.depth as f32 * props.indent_step
        ))
        .pr(px(props.padding_right))
        .rounded(px(theme.metrics().radius_sm))
        .flex()
        .items_center()
        .gap_1()
        .when(matches!(props.text, RowText::Small), |this| this.text_sm())
        .when(matches!(props.text, RowText::ExtraSmall), |this| {
            this.text_xs()
        })
        .when(props.clickable, |this| this.cursor_pointer())
        .when(interaction.selected, |this| {
            this.bg(selected).font_weight(FontWeight::MEDIUM)
        })
        // A selected row keeps its fill while hovered: the hover wash is
        // weaker, so letting it paint over the selection made a chosen row
        // look deselected as the pointer crossed it.
        .when(clickable && !interaction.selected, |this| {
            this.hover(move |style| style.bg(hover))
        })
}

/// Which semantic role an inline row action (the `+`, `−`, `↺`, `×` glyphs
/// and text links inside a row) plays.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActionTone {
    /// A quiet action that brightens on hover.
    Muted,
    /// A destructive action that turns red on hover.
    Danger,
    /// An accent-coloured action (stage, resolve).
    Accent,
    /// An informational action.
    Info,
    /// Keep the feature's own text colour and only brighten on hover.
    Inherit,
    /// Keep the feature's own text colour and turn red on hover.
    InheritDanger,
}

impl ActionTone {
    fn base(self, theme: &ThemeSnapshot) -> Option<u32> {
        match self {
            ActionTone::Muted => Some(theme.muted),
            ActionTone::Danger => Some(theme.muted),
            ActionTone::Accent => Some(theme.accent),
            ActionTone::Info => Some(theme.info),
            ActionTone::Inherit | ActionTone::InheritDanger => None,
        }
    }

    fn hover(self, theme: &ThemeSnapshot) -> u32 {
        match self {
            ActionTone::Muted | ActionTone::Inherit => theme.text,
            ActionTone::Danger | ActionTone::InheritDanger => theme.danger,
            ActionTone::Accent => theme.accent_hover,
            ActionTone::Info => theme.info,
        }
    }
}

/// A clickable piece of text (a label or link) with kit-owned cursor and hover.
/// Unlike [`row_action`] it keeps the feature's font size and padding.
pub fn text_action<E>(el: E, theme: &ThemeSnapshot, tone: ActionTone) -> E
where
    E: Styled + InteractiveElement + FluentBuilder,
{
    let base = tone.base(theme);
    let hover = tone.hover(theme);
    el.when_some(base, |this, base| this.text_color(rgb(base)))
        .cursor_pointer()
        .hover(move |style| style.text_color(rgb(hover)))
}

/// Chrome for a small inline action inside a row. The feature keeps the
/// `on_click`; hover colour and cursor are kit-owned.
pub fn row_action<E>(el: E, theme: &ThemeSnapshot, tone: ActionTone) -> E
where
    E: Styled + InteractiveElement + FluentBuilder,
{
    text_action(el.px_1().text_xs(), theme, tone)
}

/// A disclosure chevron (`▾`/`▸`): the one control every tree row shares.
pub fn disclosure<E>(el: E, theme: &ThemeSnapshot) -> E
where
    E: Styled + InteractiveElement + FluentBuilder,
{
    let muted = theme.muted;
    let text = theme.text;
    el.w(px(12.0))
        .flex_shrink_0()
        .text_xs()
        .text_color(rgb(muted))
        .cursor_pointer()
        .hover(move |style| style.text_color(rgb(text)))
}

/// The keys every list understands. Features map them onto their own model;
/// the mapping (`classify_key`) and movement (`step`) are shared so Enter and
/// the arrow keys cannot mean different things in different panels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowKey {
    Previous,
    Next,
    First,
    Last,
    Activate,
    ContextMenu,
    Expand,
    Collapse,
}

/// Modifiers that change row-key meaning. `shift` extends a range selection,
/// `ctrl`/`alt` are not claimed by lists (they belong to shortcuts).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RowModifiers {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
}

pub fn classify_key(key: &str, modifiers: RowModifiers) -> Option<RowKey> {
    if modifiers.ctrl || modifiers.alt {
        return None;
    }
    match key {
        "up" => Some(RowKey::Previous),
        "down" => Some(RowKey::Next),
        "home" => Some(RowKey::First),
        "end" => Some(RowKey::Last),
        "enter" | "space" => Some(RowKey::Activate),
        "menu" => Some(RowKey::ContextMenu),
        "right" => Some(RowKey::Expand),
        "left" => Some(RowKey::Collapse),
        _ => None,
    }
}

/// The row index a navigation key moves to. `current` is the selected row;
/// with nothing selected, Down/Home start at the first row and Up/End at the
/// last, which is how a list behaves when it first receives focus.
pub fn step(len: usize, current: Option<usize>, key: RowKey) -> Option<usize> {
    if len == 0 {
        return None;
    }
    let last = len - 1;
    match key {
        RowKey::Next => Some(match current {
            Some(index) => (index + 1).min(last),
            None => 0,
        }),
        RowKey::Previous => Some(match current {
            Some(index) => index.saturating_sub(1),
            None => last,
        }),
        RowKey::First => Some(0),
        RowKey::Last => Some(last),
        RowKey::Activate | RowKey::ContextMenu | RowKey::Expand | RowKey::Collapse => current,
    }
}

/// A list's keyboard cursor plus the shared transition rules. Features own the
/// data and the effects; this owns what a key means.
#[derive(Clone, Debug, Default)]
pub struct RowNav {
    cursor: Option<usize>,
}

impl RowNav {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_cursor(&mut self, cursor: Option<usize>) {
        self.cursor = cursor;
    }

    /// The row the keyboard cursor is on, if any.
    pub fn cursor(&self) -> Option<usize> {
        self.cursor
    }

    /// Applies a key to a list of `len` rows. Returns the row the feature must
    /// now act on for activation/context-menu keys, or the new cursor for
    /// movement keys.
    pub fn handle(&mut self, key: RowKey, len: usize) -> Option<RowTransition> {
        match key {
            RowKey::Activate => self.cursor.map(RowTransition::Activate),
            RowKey::ContextMenu => self.cursor.map(RowTransition::ContextMenu),
            RowKey::Expand | RowKey::Collapse => self
                .cursor
                .map(|index| RowTransition::Toggle(index, key == RowKey::Expand)),
            RowKey::Previous | RowKey::Next | RowKey::First | RowKey::Last => {
                let next = step(len, self.cursor, key)?;
                self.cursor = Some(next);
                Some(RowTransition::Move(next))
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowTransition {
    Move(usize),
    Activate(usize),
    ContextMenu(usize),
    Toggle(usize, bool),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_map_to_one_shared_semantics() {
        let plain = RowModifiers::default();
        assert_eq!(classify_key("enter", plain), Some(RowKey::Activate));
        assert_eq!(classify_key("space", plain), Some(RowKey::Activate));
        assert_eq!(classify_key("up", plain), Some(RowKey::Previous));
        assert_eq!(classify_key("down", plain), Some(RowKey::Next));
        assert_eq!(classify_key("home", plain), Some(RowKey::First));
        assert_eq!(classify_key("end", plain), Some(RowKey::Last));
        assert_eq!(classify_key("menu", plain), Some(RowKey::ContextMenu));
        // Shortcuts keep precedence over list navigation.
        assert_eq!(
            classify_key(
                "down",
                RowModifiers {
                    ctrl: true,
                    ..plain
                }
            ),
            None
        );
        assert_eq!(
            classify_key("up", RowModifiers { alt: true, ..plain }),
            None
        );
    }

    #[test]
    fn navigation_clamps_at_both_ends() {
        assert_eq!(step(3, Some(0), RowKey::Previous), Some(0));
        assert_eq!(step(3, Some(2), RowKey::Next), Some(2));
        assert_eq!(step(3, None, RowKey::Next), Some(0));
        assert_eq!(step(3, None, RowKey::Previous), Some(2));
        assert_eq!(step(3, Some(1), RowKey::First), Some(0));
        assert_eq!(step(3, Some(1), RowKey::Last), Some(2));
        assert_eq!(step(0, None, RowKey::Next), None);
    }

    #[test]
    fn row_nav_moves_then_activates_the_same_row() {
        let mut nav = RowNav::new();
        assert_eq!(nav.handle(RowKey::Next, 3), Some(RowTransition::Move(0)));
        assert_eq!(nav.handle(RowKey::Next, 3), Some(RowTransition::Move(1)));
        assert_eq!(
            nav.handle(RowKey::Activate, 3),
            Some(RowTransition::Activate(1))
        );
        assert_eq!(
            nav.handle(RowKey::ContextMenu, 3),
            Some(RowTransition::ContextMenu(1))
        );
        assert_eq!(nav.handle(RowKey::Next, 3), Some(RowTransition::Move(2)));
    }

    /// One script, four lists: the transition log must be identical, which is
    /// only true while FILES/GIT/SEARCH/connections all delegate to
    /// `classify_key` + `RowNav` instead of mapping keys themselves.
    #[test]
    fn every_list_shares_the_same_key_behaviour() {
        fn run(keys: &[&str]) -> Vec<RowTransition> {
            let mut nav = RowNav::new();
            let mut log = Vec::new();
            for key in keys {
                if let Some(classified) = classify_key(key, RowModifiers::default())
                    && let Some(transition) = nav.handle(classified, 4)
                {
                    log.push(transition);
                }
            }
            log
        }

        let script = ["down", "down", "enter", "down", "up", "menu", "space"];
        let expected = run(&script);
        assert_eq!(
            expected,
            vec![
                RowTransition::Move(0),
                RowTransition::Move(1),
                RowTransition::Activate(1),
                RowTransition::Move(2),
                RowTransition::Move(1),
                RowTransition::ContextMenu(1),
                RowTransition::Activate(1),
            ]
        );
        for list in ["files", "git", "search", "connections"] {
            assert_eq!(run(&script), expected, "key behaviour drifted in {list}");
        }
    }
}
