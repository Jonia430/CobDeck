//! Command palette presentation and asynchronous Server probes.
//! Pure path classification lives in `palette_path`.
use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use cob_fs::EntryKind;
use gpui_kit::assets::IconName;
use gpui_kit::base::ElementExt as _;
use gpui_kit::base::motion::{Presence, PresencePhase, Transition};
use gpui_kit::component::{
    ActiveTheme as _, Icon,
    animation::cubic_bezier,
    command::{Command, CommandGroup, CommandItem, CommandState},
    v_flex,
};
use gpui_kit::prelude::*;
use gpui_kit::*;

use super::commands::{COMMANDS, PALETTE_GROUPS, palette_command_item};
use super::palette_path::{PalettePath, palette_local_path, palette_remote_path};
use super::{DeckApp, Overlay};
use crate::i18n::{tr, tr_args};
use crate::prefs::Prefs;

#[derive(Default)]
pub(super) struct State {
    /// The gpui-kit command palette. `Some` while the overlay is mounted,
    /// including the exit transition after it closes; the entity owns the
    /// query, filtering and keyboard navigation.
    pub(super) command: Option<Entity<CommandState>>,
    /// Whether the mounted palette is open for input. Closing turns this
    /// false immediately so shortcuts and focus move on while the card fades
    /// out; `command` stays mounted until the motion finishes.
    pub(super) open: bool,
    /// Remote command-palette path probing. Remote I/O cannot run
    /// synchronously from `render`, so the query callback resolves the
    /// candidate asynchronously and stores it here.
    lookup: PaletteLookup,
}

impl PalettePath {
    fn into_target(self, ws_id: String) -> PaletteFileTarget {
        match self {
            Self::Workspace { relative, absolute } => PaletteFileTarget::Workspace {
                ws_id,
                relative,
                absolute,
            },
            Self::External { absolute } => PaletteFileTarget::External { ws_id, absolute },
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum PaletteFileTarget {
    Workspace {
        ws_id: String,
        relative: String,
        absolute: String,
    },
    External {
        ws_id: String,
        absolute: String,
    },
}

impl PaletteFileTarget {
    fn label_path(&self) -> String {
        match self {
            Self::Workspace { absolute, .. } | Self::External { absolute, .. } => absolute.clone(),
        }
    }
}

/// The asynchronous server path probe behind the command palette.
#[derive(Default)]
struct PaletteLookup {
    /// The query whose probe is stored in `resolved`.
    query: String,
    /// Bumped per query/close; a late Server probe for an older query is dropped.
    generation: u64,
    resolved: Option<PalettePath>,
}

/// Matches gpui-kit's default dialog entrance (`SlideDown`), so the command
/// palette and the settings dialog move on the same clock and curve.
const PALETTE_TRANSITION_DURATION: Duration = Duration::from_millis(250);

/// Height of the palette card from the last prepaint. The entrance uses it to
/// start the card at the same top margin the dialog's `SlideDown` clamps to,
/// rather than guessing the distance from the viewport alone.
struct PaletteCardMetrics {
    height: Rc<Cell<f32>>,
}

impl Default for PaletteCardMetrics {
    fn default() -> Self {
        Self {
            height: Rc::new(Cell::new(0.0)),
        }
    }
}

impl DeckApp {
    /// Open a path entered in the command palette. Files inside the active
    /// workspace keep the normal workspace backend; any other file gets a
    /// backend rooted at its parent so reload and save still work.
    fn open_palette_file(
        &mut self,
        target: PaletteFileTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_overlays(window, cx);
        match target {
            PaletteFileTarget::Workspace {
                ws_id, relative, ..
            } => {
                self.open_file_at(&ws_id, &relative, None, window, cx);
            }
            PaletteFileTarget::External { ws_id, absolute } => {
                self.open_external_server_file(&ws_id, &absolute, window, cx);
            }
        }
    }

    /// Whether the command palette is open for input. `palette` stays mounted
    /// through its exit transition after this turns false.
    pub(super) fn palette_active(&self) -> bool {
        self.palette.open && self.palette.command.is_some()
    }

    /// Release the command palette immediately, without an exit transition.
    pub(super) fn drop_palette(&mut self) {
        self.palette.command = None;
        self.palette.open = false;
        self.reset_palette_path();
    }

    pub(super) fn open_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let state = cx.new(|cx| CommandState::new(window, cx));
        self.palette.command = Some(state.clone());
        self.palette.open = true;
        self.reset_palette_path();
        self.settings.open = false;
        self.workspace_picker = None;
        self.show_overlay(Overlay::Palette, window, cx);
        window.defer(cx, move |window, cx| {
            state.update(cx, |state, cx| state.focus(window, cx));
        });
        cx.notify();
    }

    pub(super) fn reset_palette_path(&mut self) {
        let generation = self.palette.lookup.generation.wrapping_add(1);
        self.palette.lookup = PaletteLookup {
            generation,
            ..PaletteLookup::default()
        };
    }

    fn palette_query_changed(&mut self, query: &str, window: &mut Window, cx: &mut Context<Self>) {
        if !self.palette_active() {
            return;
        }
        self.resolve_palette_path(query, window, cx);
        cx.notify();
    }

    fn resolve_palette_path(&mut self, query: &str, window: &mut Window, cx: &mut Context<Self>) {
        let generation = self.palette.lookup.generation.wrapping_add(1);
        self.palette.lookup = PaletteLookup {
            query: query.to_string(),
            generation,
            resolved: None,
        };
        let Some(space) = self.current_space() else {
            return;
        };
        let ws_id = self.host.active_ws.clone();
        let Some(backend) = space.backend().cloned() else {
            return;
        };
        let target = if let Some(remote) = self.host.remote.as_ref() {
            palette_remote_path(query, backend.root(), &remote.home)
        } else {
            palette_local_path(query, &space.root)
        };
        let Some(target) = target else { return };
        let host_generation = self.host_generation;
        cx.spawn_in(window, async move |this, cx| {
            // Typing a path must not cost one RPC round trip per keystroke.
            cx.background_executor()
                .timer(Duration::from_millis(120))
                .await;
            let Ok(still_current) = this.update(cx, |this, _| {
                this.palette_active()
                    && this.host_generation == host_generation
                    && this.host.active_ws == ws_id
                    && this.palette.lookup.generation == generation
            }) else {
                return;
            };
            if !still_current {
                return;
            }
            let exists = match &target {
                PalettePath::Workspace { relative, .. } => {
                    matches!(
                        backend.stat(relative).resolve().await,
                        Ok(entry) if entry.kind == EntryKind::File
                    )
                }
                PalettePath::External { absolute } => {
                    let control = backend.client();
                    let absolute = absolute.clone();
                    let (tx, rx) = async_channel::bounded(1);
                    crate::runtime::runtime().spawn(async move {
                        let exists =
                            crate::backend::Backend::absolute_file_exists(control, &absolute).await;
                        let _ = tx.send(exists).await;
                    });
                    rx.recv().await.unwrap_or(false)
                }
            };
            if !exists {
                return;
            }
            let _ = this.update_in(cx, |this, _window, cx| {
                if !this.palette_active()
                    || this.host_generation != host_generation
                    || this.host.active_ws != ws_id
                    || this.palette.lookup.generation != generation
                {
                    return;
                }
                this.palette.lookup.resolved = Some(target);
                cx.notify();
            });
        })
        .detach();
    }

    /// The gpui-kit command palette: `CommandState` owns the query field,
    /// filtering, selection and Enter/Esc/arrow keys; this only supplies the
    /// command list and runs the confirmed row.
    ///
    /// The palette stays inline rather than in the dialog layer so `Command`
    /// keeps its own key context. It shares the dialog's default `SlideDown`
    /// entrance: the scrim and card fade in while the card settles from the
    /// window top, and closing plays the same motion back out before the
    /// palette entity is released.
    pub(super) fn palette_inline_overlay(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let sample = Presence::new("v1-palette-motion", self.palette.open)
            .transition(
                Transition::new(PALETTE_TRANSITION_DURATION).ease(cubic_bezier(
                    1.0 / 3.0,
                    0.72,
                    2.0 / 3.0,
                    1.0,
                )),
            )
            .sample(window, cx);
        if !sample.should_render() {
            let weak = cx.entity().downgrade();
            window.defer(cx, move |_window, cx| {
                let _ = weak.update(cx, |this, cx| {
                    if !this.palette.open && this.palette.command.is_some() {
                        this.drop_palette();
                        cx.notify();
                    }
                });
            });
            return div().into_any_element();
        }
        let progress = sample.progress.clamp(0.0, 1.0);
        let closing = sample.phase == PresencePhase::Exiting;
        let card = self.palette_card(window, cx);
        let metrics = window.use_keyed_state("v1-palette-card-metrics", cx, |_, _| {
            PaletteCardMetrics::default()
        });
        let measured = metrics.read(cx).height.clone();
        let viewport = window.viewport_size();
        let resting_top = ((viewport.height - px(measured.get())) / 2.0).max(px(0.0));
        let travel = (resting_top - px(16.0)).max(px(0.0));
        let offset_y = -travel * (1.0 - progress);
        let measure_height = measured.clone();
        div()
            .id("v1-palette-inline")
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .py_4()
            .px_4()
            .when(!closing, |this| {
                this.occlude().on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _event, window, cx| {
                        cx.stop_propagation();
                        this.close_overlays(window, cx);
                    }),
                )
            })
            .child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
                    .bg(cx.theme().overlay)
                    .opacity(progress),
            )
            .child(
                div()
                    .id("v1-palette-inline-card")
                    .debug_selector(|| "v1-palette-inline-card".into())
                    .relative()
                    .top(offset_y)
                    .occlude()
                    .opacity(progress)
                    .w_full()
                    .max_w(px(680.0))
                    .shadow_lg()
                    .when(!closing, |this| {
                        this.on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|_this, _event, _window, cx| {
                                cx.stop_propagation();
                            }),
                        )
                    })
                    .child(card)
                    .on_prepaint(move |bounds, _, _| {
                        measure_height.set(bounds.size.height.as_f32());
                    })
                    .when(closing, |this| {
                        // Let input reach the shell beneath while the card
                        // leaves, except on the card itself.
                        this.capture_any_mouse_down(|_, _, cx| cx.stop_propagation())
                            .capture_any_mouse_up(|_, _, cx| cx.stop_propagation())
                            .child(
                                div()
                                    .absolute()
                                    .inset_0()
                                    .occlude()
                                    .on_any_mouse_down(|_, _, cx| cx.stop_propagation()),
                            )
                    }),
            )
            .into_any_element()
    }

    pub(super) fn palette_card(&self, _window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(state) = self.palette.command.as_ref() else {
            return div().into_any_element();
        };
        let weak = cx.entity().downgrade();
        let cancel = weak.clone();
        let query_app = weak.clone();
        let prefs = cx.global::<Prefs>().clone();
        let query = state.read(cx).query(cx);
        let lookup = &self.palette.lookup;
        let query_text: &str = query.as_ref();
        let path_candidate = (lookup.query.as_str() == query_text)
            .then(|| lookup.resolved.clone())
            .flatten()
            .map(|path| path.into_target(self.host.active_ws.clone()));
        let mut items = Vec::with_capacity(COMMANDS.len() + usize::from(path_candidate.is_some()));
        let mut command = Command::new(state);
        let mut has_previous_group = false;
        if let Some(path) = path_candidate.as_ref() {
            let path_text = path.label_path();
            items.push(
                CommandItem::new()
                    .label(tr_args("打开文件：{path}", &[("path", path_text.clone())]))
                    .keywords([query.to_string(), path_text])
                    .icon(Icon::new(IconName::FileText)),
            );
        }
        if let Some(path_item) = items.into_iter().next() {
            command = command.group(CommandGroup::new().label(tr("建议")).item(path_item));
            has_previous_group = true;
        }
        for group in PALETTE_GROUPS {
            if has_previous_group {
                command = command.separator();
            }
            command = command.group(
                CommandGroup::new().label(group.label()).items(
                    group
                        .commands()
                        .iter()
                        .map(|cmd| palette_command_item(*cmd, &prefs)),
                ),
            );
            has_previous_group = true;
        }
        let path_offset = usize::from(path_candidate.is_some());
        let palette_path = path_candidate;

        v_flex()
            .id("v1-palette-card")
            .occlude()
            .w_full()
            .overflow_hidden()
            .child(
                command
                    .bordered(true)
                    .max_h(px(420.0))
                    .placeholder(tr("搜索命令，或输入文件路径…"))
                    .on_query(move |query, window, cx| {
                        let _ = query_app.update(cx, |this, cx| {
                            this.palette_query_changed(query, window, cx);
                        });
                    })
                    .on_confirm(move |path, window, cx| {
                        if path_offset == 1 && path.section == 0 && path.row == 0 {
                            if let Some(path) = palette_path.clone() {
                                let _ = weak.update(cx, |this, cx| {
                                    this.open_palette_file(path, window, cx);
                                });
                            }
                        } else if let Some(cmd) = PALETTE_GROUPS
                            .get(path.section.saturating_sub(path_offset))
                            .and_then(|group| group.commands().get(path.row))
                            .copied()
                        {
                            let _ = weak.update(cx, |this, cx| {
                                this.run_command(cmd, window, cx);
                            });
                        }
                    })
                    .on_cancel(move |window, cx| {
                        // Cancel runs inside the palette's own action
                        // dispatch; close from the next effect cycle so the
                        // entity is not dropped mid-update.
                        window.defer(cx, {
                            let weak = cancel.clone();
                            move |window, cx| {
                                let _ = weak.update(cx, |this, cx| {
                                    if this.palette_active() {
                                        this.close_overlays(window, cx);
                                    }
                                });
                            }
                        });
                    }),
            )
            .into_any_element()
    }
}
