//! SCM / Git: dock rendering and the actions behind it.
//!
//! Child module of `app`. The methods were moved out of `app.rs` mechanically,
//! so they still take `&self`/`&mut self` on `CobDeckApp` and share the fields
//! defined in the parent module. Cross-module calls are `pub(super)`; this
//! split does not change behavior.

use super::pane_icons::{FILES_CHEVRON_DOWN_ICON, FILES_CHEVRON_RIGHT_ICON, svg_path_icon};
use super::*;

use cob_gitcmd::{GitCommand, PathPlatform};

type LocalGitTask = Box<dyn FnOnce() + Send + 'static>;

/// A per-window serial executor for local Git work.
///
/// Submitting is non-blocking; commands run in FIFO order on one background
/// thread so a status read cannot overtake a commit and two mutations cannot
/// rewrite the index concurrently.
pub(super) struct LocalGitWorker {
    tasks: async_channel::Sender<LocalGitTask>,
}

impl LocalGitWorker {
    pub(super) fn new() -> Self {
        let (tasks, queue) = async_channel::unbounded();
        std::thread::Builder::new()
            .name("cobdeck-local-git".to_string())
            .spawn(move || {
                while let Ok(task) = queue.recv_blocking() {
                    // One panicking command must not take down the queue and
                    // strand every later refresh or user action.
                    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(task));
                }
            })
            .expect("spawn local Git worker");
        Self { tasks }
    }

    fn submit(&self, task: impl FnOnce() + Send + 'static) -> bool {
        self.tasks.try_send(Box::new(task)).is_ok()
    }
}

/// Width reserved for a file row's action buttons. The buttons are built only
/// for the row under the pointer, but the space is always reserved so the name
/// column does not shift as the pointer moves between rows.
const GIT_ACTION_SLOT: f32 = 54.0;

/// Input for one background refresh in [`CobDeckApp::sync_git_async`]: reuse
/// an open repository or open one from the workspace root.
enum LocalGitStart {
    Existing(GitRepo),
    Open(PathBuf),
}

/// Branch, log and stash data, fetched only while the GIT panel is visible.
struct LocalGitDetails {
    branches: Vec<String>,
    branch_details: Vec<GitBranch>,
    log: Vec<GitCommit>,
    stashes: Vec<GitStash>,
}

/// Everything one background refresh produces.
struct LocalGitRefresh {
    repo: GitRepo,
    status: Result<GitStatus, cob_git::GitError>,
    details: Option<LocalGitDetails>,
}

/// What a background local refresh should do beyond reading the status.
#[derive(Clone, Copy)]
struct GitRefreshOptions {
    /// Fetch branch, log and stash data; only the GIT panel paints them.
    details: bool,
    /// A failed status clears the previous snapshot instead of leaving it
    /// visible next to the error (activation cannot trust the old context).
    clear_on_error: bool,
    /// Recompute the active editor's Quick Diff gutter after a status read.
    quick_diff: bool,
}

/// The GIT panel is the only consumer of the branch, log and stash lists, so
/// activation refreshes them only when that panel is actually on screen.
fn git_panel_visible(show_dock: bool, tab: DockTab) -> bool {
    show_dock && tab == DockTab::Git
}

/// Buffers larger than this skip the gutter marks: the line diff would cost
/// more than the decorations are worth, and the LCS budget would fall back to
/// the greedy matcher anyway.
const QUICK_DIFF_MAX_BYTES: usize = 2 * 1024 * 1024;

/// Map in-process line changes onto the gutter's mark model.
fn quick_diff_marks(baseline: &str, text: &str) -> Vec<QuickDiffMark> {
    cob_git::changed_lines(baseline, text)
        .into_iter()
        .map(|change| QuickDiffMark {
            line: change.line,
            kind: match change.kind {
                cob_git::ChangeKind::Added => QuickDiffKind::Added,
                cob_git::ChangeKind::Modified => QuickDiffKind::Modified,
                cob_git::ChangeKind::Deleted => QuickDiffKind::Deleted,
            },
        })
        .collect()
}

fn smart_commit_decision_from_status(
    snapshot: &ScmSnapshot,
    status: &GitStatus,
    enabled: bool,
    tracked_only: bool,
) -> (SmartCommitPlan, Vec<String>) {
    let staged = snapshot
        .section(ScmSectionKind::Staged)
        .map(|section| section.count())
        .unwrap_or(0);
    let changes = snapshot
        .section(ScmSectionKind::Changes)
        .map(|section| section.count())
        .unwrap_or(0);
    let untracked_only = status
        .files
        .iter()
        .filter(|file| file.index == '?' || file.kind == "untracked")
        .count();
    let changes_tracked = changes.saturating_sub(untracked_only);
    let plan = cob_scm::smart_commit_plan(
        staged,
        changes_tracked,
        untracked_only,
        enabled,
        tracked_only,
    );
    let paths = match plan {
        SmartCommitPlan::StageTracked => snapshot
            .section(ScmSectionKind::Changes)
            .map(|section| {
                section
                    .resources
                    .iter()
                    .filter(|resource| resource.code != 'U')
                    .map(|resource| resource.path.clone())
                    .collect()
            })
            .unwrap_or_default(),
        _ => Vec::new(),
    };
    (plan, paths)
}

impl CobDeckApp {
    /// Run one local Git command sequence off the UI thread. Results are
    /// ignored when the active repository changed while the task was queued.
    fn run_local_git_task<T, F, A>(&mut self, work: F, apply: A, cx: &mut Context<Self>) -> bool
    where
        T: Send + 'static,
        F: FnOnce() -> T + Send + 'static,
        A: FnOnce(&mut Self, T, &mut Context<Self>) + 'static,
    {
        let generation = self.git_context_generation;
        let (tx, rx) = async_channel::bounded(1);
        let submitted = self.local_git_worker.submit(move || {
            let result = work();
            let _ = tx.send_blocking(result);
        });
        if !submitted {
            self.git_error = Some("local Git worker is unavailable".to_string());
            cx.notify();
            return false;
        }
        self.git_operation_pending += 1;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = rx.recv().await;
            let _ = this.update(cx, |this, cx| {
                this.git_operation_pending = this.git_operation_pending.saturating_sub(1);
                if this.git_context_generation == generation {
                    match result {
                        Ok(result) => apply(this, result, cx),
                        Err(_) => {
                            this.git_error =
                                Some("local Git task failed in the background".to_string())
                        }
                    }
                    cx.notify();
                }
            });
        })
        .detach();
        true
    }

    /// Run work tied to a specific diff tab rather than the active repository.
    /// Its completion remains valid after a workspace switch because the tab
    /// records the repository it was opened from.
    pub(in crate::app) fn run_local_git_job<T, F, A>(
        &mut self,
        work: F,
        apply: A,
        cx: &mut Context<Self>,
    ) -> bool
    where
        T: Send + 'static,
        F: FnOnce() -> T + Send + 'static,
        A: FnOnce(&mut Self, T, &mut Context<Self>) + 'static,
    {
        let (tx, rx) = async_channel::bounded(1);
        let submitted = self.local_git_worker.submit(move || {
            let result = work();
            let _ = tx.send_blocking(result);
        });
        if !submitted {
            self.git_error = Some("local Git worker is unavailable".to_string());
            cx.notify();
            return false;
        }
        self.git_operation_pending += 1;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = rx.recv().await;
            let _ = this.update(cx, |this, cx| {
                this.git_operation_pending = this.git_operation_pending.saturating_sub(1);
                match result {
                    Ok(result) => apply(this, result, cx),
                    Err(_) => {
                        this.git_error = Some("local Git task failed in the background".to_string())
                    }
                }
                cx.notify();
            });
        })
        .detach();
        true
    }

    /// Index of the GIT row under the pointer, if the pointer is over the list.
    ///
    /// It is derived from the list bounds (captured after prepaint), the list's
    /// scroll offset and the fixed row height. That replaces one hover listener
    /// per row: a repaint happens whenever the hovered row changes, and the
    /// index then points at the new row.
    fn git_hovered_row(&self, scroll: &UniformListScrollHandle, window: &Window) -> Option<usize> {
        let bounds = self.git_list_bounds.get()?;
        let mouse = window.mouse_position();
        if !bounds.contains(&mouse) {
            return None;
        }
        let offset = scroll.0.borrow().base_handle.offset();
        let y = f32::from(mouse.y - bounds.origin.y) - f32::from(offset.y);
        if y < 0.0 {
            return None;
        }
        Some((y / LIST_ROW_HEIGHT).floor() as usize)
    }

    /// Render one row of the virtualized SCM list. Only the visible slice is
    /// built each frame, which keeps dragging/resizing smooth even when the
    /// repository has thousands of changed paths.
    fn render_git_panel_row(
        &self,
        row: &GitPanelRow,
        index: usize,
        hover: Option<usize>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match row {
            GitPanelRow::Section {
                kind,
                count,
                empty,
                open,
            } => self.git_section_header(*kind, *count, *empty, *open, cx),
            GitPanelRow::Empty => div()
                .h(px(LIST_ROW_HEIGHT))
                .px_3()
                .flex()
                .items_center()
                .text_xs()
                .text_color(rgba(self.theme.faint))
                .child(self.tr("No changes", "没有更改"))
                .into_any_element(),
            GitPanelRow::Folder {
                section,
                depth,
                name,
                key,
                path_prefix,
                count,
                collapsed,
                ordered,
            } => self.git_folder_row(
                *section,
                *depth,
                name,
                key,
                path_prefix,
                *count,
                *collapsed,
                ordered.clone(),
                cx,
            ),
            GitPanelRow::File {
                section,
                depth,
                name,
                file,
                badge,
                ids,
                ordered,
                drag,
            } => self.git_file_row(
                file.as_ref(),
                badge,
                *section,
                *depth,
                name,
                ids,
                ordered.clone(),
                drag.clone(),
                hover == Some(index),
                cx,
            ),
        }
    }

    fn git_section_header(
        &self,
        kind: ScmSectionKind,
        count: usize,
        empty: bool,
        open: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (label_en, label_zh) = match kind {
            ScmSectionKind::Merge => ("MERGE CHANGES", "合并更改"),
            ScmSectionKind::Staged => ("STAGED CHANGES", "已暂存的更改"),
            ScmSectionKind::Changes => ("CHANGES", "更改"),
            ScmSectionKind::Untracked => ("UNTRACKED CHANGES", "未跟踪的更改"),
        };
        let staged = kind == ScmSectionKind::Staged;
        let (action_en, action_zh) = if staged {
            ("Unstage all", "全部取消暂存")
        } else {
            ("Stage all", "全部暂存")
        };
        // VS Code's SCM groups: the title is the left column, the count is a
        // badge at the far right and the bulk action is one glyph there too
        // (`+` stage all, `−` unstage all) instead of a text link squeezed
        // between the title and the count. The Staged/Changes groups stay
        // stacked vertically, staged first.
        let id = kind.id();
        let action_theme = self.theme.clone();
        let action_lines = vec![self.tr(action_en, action_zh).to_string()];
        kit::row(
            div()
                .id(SharedString::from(format!("git-section-{id}")))
                // Rows inside `uniform_list` are laid out at their content
                // width unless they ask for the full one, so without this the
                // count badge and the bulk action would sit next to the title
                // instead of at the right edge of the row (VS Code's group
                // header).
                .w_full()
                .text_color(rgba(self.theme.muted)),
            &self.theme,
            kit::RowProps::list(),
        )
        .on_click(cx.listener(move |this, _event, _window, cx| {
            this.scm.toggle_section(kind);
            this.git_rows_revision = this.git_rows_revision.wrapping_add(1);
            cx.notify();
        }))
        .child(div().w(px(12.0)).child(if open { "▾" } else { "▸" }))
        .child(
            div()
                .text_xs()
                .text_color(rgba(self.theme.text_secondary))
                .child(self.tr(label_en, label_zh)),
        )
        .child(div().flex_1())
        .child(
            div()
                .flex_shrink_0()
                .px_1()
                .rounded(px(self.theme.metrics().radius_sm))
                .bg(rgba(self.theme.accent_bg))
                .text_size(crate::ui::ui_size(10.0))
                .text_color(rgba(self.theme.accent))
                .child(count.to_string()),
        )
        .when(!empty, |this| {
            this.child(
                kit::row_action(
                    div().id(SharedString::from(format!("git-section-action-{id}"))),
                    &self.theme,
                    kit::ActionTone::Muted,
                )
                .on_click(cx.listener(move |this, _event, _window, cx| {
                    cx.stop_propagation();
                    match kind {
                        ScmSectionKind::Staged => this.git_unstage_section(kind, cx),
                        _ => this.git_stage_section(kind, cx),
                    }
                }))
                .tooltip(move |_window, cx| {
                    cx.new(|_| TextTooltip::new(action_theme.clone(), action_lines.clone()))
                        .into()
                })
                .child(if staged { "−" } else { "+" }),
            )
        })
        .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn git_file_row(
        &self,
        file: &GitFile,
        badge: &FileBadge,
        kind: ScmSectionKind,
        depth: usize,
        name: &str,
        ids: &GitRowIds,
        ordered: Rc<Vec<String>>,
        drag: Rc<FileDrag>,
        hovered: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // Every clone below is a refcount bump: the path and the element ids
        // are shared with the row model instead of being rebuilt per frame.
        let open_path = ids.path.clone();
        let open_orig = file.orig_path.clone();
        let select_path = ids.path.clone();
        let context_path = ids.path.clone();
        // Shared with the whole section instead of copied per row.
        let ordered_for_click = ordered;
        let display = name.to_string();
        // A deleted resource reads as struck-through, like VS Code; the `D`
        // badge stays as the machine-readable marker.
        let deleted = file.label == "D";
        let icon_name = name.rsplit('/').next().unwrap_or(name);
        let entry_icon = self.file_tree_entry_icon(icon_name, false, false, false);
        let staged = kind == ScmSectionKind::Staged;
        let drag_theme = self.theme.clone();
        let selected = self.scm.is_selected(kind, &ids.path);
        let row = kit::row(
            // `uniform_list` lays an item out at its content width unless it
            // asks for the full one, so the fixed action slot (and the
            // hover/selection band) would hug the file name instead of
            // sitting at the row's right edge.
            div().id(ids.row.clone()).w_full(),
            &self.theme,
            kit::RowProps {
                padding_left: 6.0,
                ..kit::RowProps::tree(depth)
                    .selected(selected)
                    .text(kit::RowText::Small)
            },
        )
        .on_drag((*drag).clone(), move |drag, _, _, cx| {
            cx.new(|_| FileDragGhost {
                label: drag.label.clone(),
                theme: drag_theme.clone(),
            })
        })
        .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
            // The list owns the keyboard while a row has focus, so the
            // shared arrow/Enter semantics apply right after a click.
            window.focus(&this.git_focus, cx);
            let (ctrl, shift) = match event {
                ClickEvent::Mouse(event) => (
                    event.down.modifiers.control || event.down.modifiers.platform,
                    event.down.modifiers.shift,
                ),
                ClickEvent::Keyboard(_) => (false, false),
                ClickEvent::Touch(_) => (false, false),
            };
            if shift {
                let anchor = this
                    .scm
                    .anchor_path(kind)
                    .unwrap_or_else(|| select_path.to_string());
                this.scm
                    .select_range(kind, &ordered_for_click, &anchor, &select_path);
            } else if ctrl {
                this.scm.toggle_selection(kind, &select_path);
            } else {
                this.scm.select_only(kind, &select_path);
                this.open_diff(&open_path, open_orig.as_deref(), staged, cx);
            }
            // The drag payload is part of the row model, so a selection
            // change has to rebuild it.
            this.git_rows_revision = this.git_rows_revision.wrapping_add(1);
            cx.notify();
        }))
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                if !this.scm.is_selected(kind, &context_path) {
                    this.scm.select_only(kind, &context_path);
                    this.git_rows_revision = this.git_rows_revision.wrapping_add(1);
                }
                this.open_context_menu(
                    ContextMenuTarget::GitResource {
                        section: kind,
                        path: context_path.to_string(),
                    },
                    f32::from(event.position.x),
                    f32::from(event.position.y),
                    window,
                    cx,
                );
            }),
        )
        // A blank disclosure gutter keeps files aligned with their parent
        // folders, exactly like the FILES tree. GIT-only actions and the status
        // marker are added after this shared prefix.
        .child(div().w(px(12.0)).flex_shrink_0())
        .child(
            div()
                .w(px(14.0))
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .child(entry_icon),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .overflow_hidden()
                .line_clamp(1)
                .text_ellipsis()
                .text_sm()
                .text_color(rgba(self.theme.text_secondary))
                .when(deleted, |this| this.line_through())
                .child(display),
        );
        // The action buttons exist only for the row under the pointer: a
        // painted GIT list otherwise creates 3–6 hitboxes per file row, and
        // every mouse event hit-tests all of them. The fixed-width slot keeps
        // the name column from shifting as the buttons appear.
        let mut actions: Vec<AnyElement> = Vec::new();
        if hovered {
            let path = ids.path.clone();
            let hunk_path = ids.path.clone();
            let discard_path = ids.path.clone();
            if staged {
                actions.push(
                    kit::row_action(
                        div().id(ids.primary.clone()),
                        &self.theme,
                        kit::ActionTone::Muted,
                    )
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        cx.stop_propagation();
                        this.git_unstage(path.to_string(), cx);
                    }))
                    .child("−")
                    .into_any_element(),
                );
                actions.push(
                    kit::row_action(
                        div().id(ids.hunks.clone()),
                        &self.theme,
                        kit::ActionTone::Muted,
                    )
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        cx.stop_propagation();
                        this.open_hunks(hunk_path.to_string(), true, cx);
                    }))
                    .child("▤")
                    .into_any_element(),
                );
                actions.push(
                    kit::row_action(
                        div().id(ids.discard.clone()),
                        &self.theme,
                        kit::ActionTone::Danger,
                    )
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        cx.stop_propagation();
                        this.pending_discard = Some(PendingDiscard {
                            path: discard_path.to_string(),
                            staged: true,
                        });
                        cx.notify();
                    }))
                    .child("↺")
                    .into_any_element(),
                );
            } else {
                let resolving = kind == ScmSectionKind::Merge;
                if let (Some(ours), Some(theirs)) = (ids.ours.clone(), ids.theirs.clone()) {
                    let ours_path = ids.path.clone();
                    let theirs_path = ids.path.clone();
                    actions.push(
                        kit::row_action(div().id(ours), &self.theme, kit::ActionTone::Accent)
                            .on_click(cx.listener(move |this, _event, _window, cx| {
                                cx.stop_propagation();
                                this.resolve_git_conflict(
                                    ours_path.to_string(),
                                    Some(ConflictSide::Ours),
                                    cx,
                                );
                            }))
                            .child("O")
                            .into_any_element(),
                    );
                    actions.push(
                        kit::row_action(div().id(theirs), &self.theme, kit::ActionTone::Info)
                            .on_click(cx.listener(move |this, _event, _window, cx| {
                                cx.stop_propagation();
                                this.resolve_git_conflict(
                                    theirs_path.to_string(),
                                    Some(ConflictSide::Theirs),
                                    cx,
                                );
                            }))
                            .child("T")
                            .into_any_element(),
                    );
                }
                actions.push(
                    kit::row_action(
                        div().id(ids.primary.clone()),
                        &self.theme,
                        kit::ActionTone::Accent,
                    )
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        cx.stop_propagation();
                        this.git_stage(path.to_string(), cx);
                    }))
                    .child(if resolving { "✓" } else { "+" })
                    .into_any_element(),
                );
                // Conflicts have no meaningful hunk preview and must not be
                // discarded from this row; staging the file is the resolve action.
                if !resolving {
                    actions.push(
                        kit::row_action(
                            div().id(ids.hunks.clone()),
                            &self.theme,
                            kit::ActionTone::Muted,
                        )
                        .on_click(cx.listener(move |this, _event, _window, cx| {
                            cx.stop_propagation();
                            this.open_hunks(hunk_path.to_string(), false, cx);
                        }))
                        .child("▤")
                        .into_any_element(),
                    );
                    actions.push(
                        kit::row_action(
                            div().id(ids.discard.clone()),
                            &self.theme,
                            kit::ActionTone::Danger,
                        )
                        .on_click(cx.listener(move |this, _event, _window, cx| {
                            cx.stop_propagation();
                            this.pending_discard = Some(PendingDiscard {
                                path: discard_path.to_string(),
                                staged: false,
                            });
                            cx.notify();
                        }))
                        .child("↺")
                        .into_any_element(),
                    );
                }
            }
        }
        row.child(
            div()
                .w(px(GIT_ACTION_SLOT))
                .flex_shrink_0()
                .flex()
                .justify_end()
                .children(actions),
        )
        // Keep the compact Git status marker at the far right, while hover
        // actions stay immediately before it. The marker uses the FILES badge
        // and tooltip, so both trees describe the same status the same way.
        .child(self.file_badge_element(badge, ids.badge.clone(), false))
        .into_any_element()
    }

    fn git_folder_row(
        &self,
        section: ScmSectionKind,
        depth: usize,
        name: &str,
        key: &str,
        path_prefix: &str,
        count: usize,
        collapsed: bool,
        ordered: Rc<Vec<String>>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let key_for_click = key.to_string();
        let display = name.to_string();
        let disclosure_icon = if collapsed {
            FILES_CHEVRON_RIGHT_ICON
        } else {
            FILES_CHEVRON_DOWN_ICON
        };
        let entry_icon = self.file_tree_entry_icon(name, true, !collapsed, false);
        let stage_prefix = path_prefix.to_string();
        let stage_ordered = ordered;
        let stage_action = (section != ScmSectionKind::Staged).then(|| {
            kit::row_action(
                div().id(SharedString::from(format!("git-folder-stage-{key}"))),
                &self.theme,
                kit::ActionTone::Accent,
            )
            .on_click(cx.listener(move |this, _event, _window, cx| {
                cx.stop_propagation();
                this.git_stage_many(
                    git_paths_under_directory(stage_ordered.as_ref(), &stage_prefix),
                    cx,
                );
            }))
            .child("+")
        });
        kit::row(
            div()
                .id(SharedString::from(format!("git-tree-{key}")))
                .w_full(),
            &self.theme,
            kit::RowProps {
                padding_left: 6.0,
                ..kit::RowProps::tree(depth).text(kit::RowText::Small)
            },
        )
        .on_click(cx.listener(move |this, _event, _window, cx| {
            if !this.git_tree_collapsed.remove(&key_for_click) {
                this.git_tree_collapsed.insert(key_for_click.clone());
            }
            this.git_rows_revision = this.git_rows_revision.wrapping_add(1);
            cx.notify();
        }))
        .child(
            div()
                .w(px(12.0))
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .child(svg_path_icon(disclosure_icon, self.theme.faint, 10.0)),
        )
        .child(
            div()
                .w(px(14.0))
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .child(entry_icon),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .overflow_hidden()
                .line_clamp(1)
                .text_ellipsis()
                .text_sm()
                .text_color(rgba(self.theme.text_secondary))
                .child(display),
        )
        .child(
            div()
                .text_xs()
                .text_color(rgba(self.theme.faint))
                .child(count.to_string()),
        )
        .when_some(stage_action, |row, action| row.child(action))
        .into_any_element()
    }

    /// The selectable files of the GIT panel in paint order: the cached row
    /// model when it is current (tree folders and collapsed sections already
    /// applied), otherwise the visible sections. Keyboard navigation reads this
    /// instead of `git_status.files`, so Up/Down visits exactly what is shown.
    pub(super) fn git_navigation_rows(&self) -> Vec<(ScmSectionKind, Rc<GitFile>)> {
        let cached = {
            let cache = self.git_rows_cache.borrow();
            (cache.0 == self.git_rows_revision).then(|| cache.1.clone())
        };
        let mut out = Vec::new();
        if let Some(rows) = cached {
            for row in rows.iter() {
                if let GitPanelRow::File { section, file, .. } = row {
                    out.push((*section, file.clone()));
                }
            }
            return out;
        }
        let Some(status) = self.git_status.as_ref() else {
            return out;
        };
        let options = self.scm_options();
        let file_by_path: HashMap<&str, &GitFile> = status
            .files
            .iter()
            .map(|file| (file.path.as_str(), file))
            .collect();
        if let Some(snapshot) = self.scm.snapshot.as_ref() {
            for section in snapshot.visible_sections(&options) {
                if self.scm.is_collapsed(section.kind) {
                    continue;
                }
                for resource in &section.resources {
                    if let Some(file) = file_by_path.get(resource.path.as_str()) {
                        out.push((section.kind, Rc::new((*file).clone())));
                    }
                }
            }
        }
        out
    }

    /// Keyboard semantics for the GIT list, the same `kit::row` mapping FILES
    /// uses. Arrows move the SCM selection, Enter opens the diff, the menu key
    /// opens the row's context menu.
    pub(super) fn handle_git_row_key(
        &mut self,
        key: kit::RowKey,
        shift: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rows = self.git_navigation_rows();
        if rows.is_empty() {
            return;
        }
        let current = rows
            .iter()
            .position(|(kind, file)| self.scm.is_selected(*kind, &file.path));
        let mut nav = kit::RowNav::new();
        nav.set_cursor(current);
        let Some(transition) = nav.handle(key, rows.len()) else {
            return;
        };
        match transition {
            kit::RowTransition::Move(next) => {
                let (kind, file) = rows[next].clone();
                if shift && let Some(index) = current {
                    // Shift+arrow extends the range inside one section,
                    // matching Shift+click.
                    if rows[index].0 == kind {
                        let ordered: Vec<String> = rows
                            .iter()
                            .filter(|(row_kind, _)| *row_kind == kind)
                            .map(|(_, row_file)| row_file.path.clone())
                            .collect();
                        let anchor = rows[index].1.path.clone();
                        self.scm.select_range(kind, &ordered, &anchor, &file.path);
                    } else {
                        self.scm.select_only(kind, &file.path);
                    }
                } else {
                    self.scm.select_only(kind, &file.path);
                }
                self.git_rows_revision = self.git_rows_revision.wrapping_add(1);
                let _ = self.columns.git.update(cx, |git, _| {
                    git.scroll_to_item(next, ScrollStrategy::Center);
                });
                cx.notify();
            }
            kit::RowTransition::Activate(index) => {
                let (kind, file) = rows[index].clone();
                let staged = kind == ScmSectionKind::Staged;
                self.open_diff(&file.path, file.orig_path.as_deref(), staged, cx);
            }
            kit::RowTransition::ContextMenu(index) => {
                let (kind, file) = rows[index].clone();
                let position = window.mouse_position();
                self.open_context_menu(
                    ContextMenuTarget::GitResource {
                        section: kind,
                        path: file.path.clone(),
                    },
                    f32::from(position.x),
                    f32::from(position.y),
                    window,
                    cx,
                );
            }
            kit::RowTransition::Toggle(_, _) => {}
        }
    }

    /// Render the body of the GIT dock tab.
    pub(super) fn render_git(
        &self,
        scroll: &UniformListScrollHandle,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let scroll = scroll.clone();
        let Some(status) = self.git_status.as_ref() else {
            return div()
                .flex_1()
                .flex()
                .flex_col()
                .gap_2()
                .p_3()
                .child(
                    div()
                        .text_sm()
                        .text_color(rgba(self.theme.text))
                        .child(self.tr("Git unavailable", "Git 不可用")),
                )
                .child(
                    div().text_xs().text_color(rgba(self.theme.muted)).child(
                        self.git_error
                            .clone()
                            .unwrap_or_else(|| "not a git repository".to_string()),
                    ),
                )
                .into_any_element();
        };

        let branch = status.branch.clone();
        let ahead = status.ahead;
        let behind = status.behind;
        let options = self.scm_options();
        // Borrow the cached snapshot; only build a fallback when the panel is
        // rendered before the first refresh has populated it.
        let fallback;
        let snapshot = match self.scm.snapshot.as_ref() {
            Some(snapshot) => snapshot,
            None => {
                fallback = ScmSnapshot::from_status(status, &options);
                &fallback
            }
        };
        let tree_view = self.git_tree_view;
        let graph_open = self.git_graph_open;
        let git_list_bounds = self.git_list_bounds.clone();
        // The branch list is a picker, not a pinned section: while it is open
        // it owns the panel's flexible height, so the graph and stash sections
        // step aside instead of squeezing it into a partial row.
        let picking_branch = self.show_branches;
        // The graph and stash sections are pinned; the picker replaces them
        // while it is open.
        let pinned = !picking_branch;

        let top = div()
            .px_2()
            .py_1()
            .flex()
            .items_center()
            .gap_2()
            .border_b_1()
            .border_color(rgba(self.theme.border))
            .child(
                div()
                    .id("git-branch")
                    .flex_1()
                    .text_sm()
                    .text_color(rgba(self.theme.text))
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.show_branches = !this.show_branches;
                        cx.notify();
                    }))
                    .child(format!("⑂ {branch}")),
            )
            .when(ahead > 0, |this| {
                this.child(
                    div()
                        .text_xs()
                        .text_color(rgba(self.theme.accent))
                        .child(format!("↑{ahead}")),
                )
            })
            .when(behind > 0, |this| {
                this.child(
                    div()
                        .text_xs()
                        .text_color(rgba(self.theme.danger))
                        .child(format!("↓{behind}")),
                )
            })
            .when(self.git_operation_pending > 0, |this| {
                this.child(
                    div()
                        .text_xs()
                        .text_color(rgba(self.theme.muted))
                        .child(self.tr("working…", "处理中…")),
                )
            })
            .child(
                kit::text_action(div(), &self.theme, kit::ActionTone::Inherit)
                    .id("git-view-toggle")
                    .px_1()
                    .text_xs()
                    .text_color(rgba(if tree_view {
                        self.theme.accent
                    } else {
                        self.theme.muted
                    }))
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.git_tree_view = !this.git_tree_view;
                        this.git_rows_revision = this.git_rows_revision.wrapping_add(1);
                        cx.notify();
                    }))
                    .child(if tree_view {
                        format!("⊞ {}", self.tr("tree", "树形"))
                    } else {
                        format!("☰ {}", self.tr("list", "列表"))
                    }),
            )
            // Fetch / pull / push / stash live in a labelled dropdown: four
            // single-letter buttons in the header were cryptic and noisy.
            .child(
                kit::row_action(div().id("git-actions"), &self.theme, kit::ActionTone::Muted)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, event: &MouseDownEvent, window, cx| {
                            cx.stop_propagation();
                            this.open_context_menu(
                                ContextMenuTarget::GitActions,
                                f32::from(event.position.x),
                                f32::from(event.position.y),
                                window,
                                cx,
                            );
                        }),
                    )
                    .child("⋯"),
            )
            .child(
                kit::row_action(div().id("git-refresh"), &self.theme, kit::ActionTone::Muted)
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.refresh_git(cx);
                    }))
                    .child("↻"),
            );

        // Branch rows scroll; the new-branch action and its name form are a
        // pinned footer so a long branch list can never push them out of the
        // picker (the same reason the list itself is not height-capped).
        let mut branch_rows: Vec<AnyElement> = Vec::new();
        let mut branch_footer: Vec<AnyElement> = Vec::new();
        if picking_branch {
            let details: Vec<GitBranch> = if self.git_branch_details.is_empty() {
                self.git_branches
                    .iter()
                    .map(|name| GitBranch {
                        name: name.clone(),
                        current: name == &branch,
                        upstream: None,
                        ahead: 0,
                        behind: 0,
                    })
                    .collect()
            } else {
                self.git_branch_details.clone()
            };
            for candidate in &details {
                let is_current = candidate.current || candidate.name == branch;
                let candidate_name = candidate.name.clone();
                let delete_name = candidate.name.clone();
                let upstream = candidate.upstream.clone();
                let ahead = candidate.ahead;
                let behind = candidate.behind;
                branch_rows.push(
                    kit::row(
                        div().id(SharedString::from(format!("git-branch-{}", candidate.name))),
                        &self.theme,
                        kit::RowProps {
                            padding_left: 12.0,
                            ..kit::RowProps::list().selected(is_current)
                        },
                    )
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.switch_git_branch(candidate_name.clone(), cx);
                    }))
                    .child(
                        div()
                            .text_color(rgba(if is_current {
                                self.theme.accent
                            } else {
                                self.theme.muted
                            }))
                            .child(if is_current { "●" } else { "○" }),
                    )
                    .child(
                        div()
                            .flex_1()
                            .text_color(rgba(self.theme.text))
                            .child(candidate.name.clone()),
                    )
                    .when_some(upstream, |this, upstream| {
                        this.child(
                            div()
                                .text_color(rgba(self.theme.faint))
                                .child(format!("→ {upstream}")),
                        )
                    })
                    .when(ahead > 0, |this| {
                        this.child(
                            div()
                                .text_color(rgba(self.theme.accent))
                                .child(format!("↑{ahead}")),
                        )
                    })
                    .when(behind > 0, |this| {
                        this.child(
                            div()
                                .text_color(rgba(self.theme.danger))
                                .child(format!("↓{behind}")),
                        )
                    })
                    .when(!is_current, |this| {
                        this.child(
                            kit::row_action(
                                div().id(SharedString::from(format!(
                                    "git-branch-delete-{}",
                                    candidate.name
                                ))),
                                &self.theme,
                                kit::ActionTone::Danger,
                            )
                            .on_click(cx.listener(move |this, event: &ClickEvent, _window, cx| {
                                cx.stop_propagation();
                                let _ = event;
                                this.delete_git_branch(delete_name.clone(), cx);
                            }))
                            .child("×"),
                        )
                    })
                    .into_any_element(),
                );
            }
            branch_footer.push(
                kit::row(
                    div()
                        .id("git-new-branch")
                        .text_color(rgba(self.theme.accent)),
                    &self.theme,
                    kit::RowProps {
                        padding_left: 12.0,
                        ..kit::RowProps::list()
                    },
                )
                .on_click(cx.listener(|this, _event, window, cx| {
                    this.start_new_branch(window, cx);
                }))
                .child("+")
                .child(self.tr("New branch", "新建分支"))
                .into_any_element(),
            );
            if let Some(input) = self.branch_input.clone() {
                branch_footer.push(
                    div()
                        .px_3()
                        .py_1()
                        .flex_shrink_0()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(input)
                        .child(
                            div()
                                .flex()
                                .gap_1()
                                .child(
                                    kit::button(
                                        div().id("git-branch-create"),
                                        &self.theme,
                                        kit::ButtonKind::Accent,
                                        kit::ButtonSize::Compact,
                                    )
                                    .on_click(cx.listener(|this, _event, _window, cx| {
                                        this.commit_new_branch(cx);
                                    }))
                                    .child(self.tr("Create", "创建")),
                                )
                                .child(
                                    kit::button(
                                        div()
                                            .id("git-branch-cancel")
                                            .text_color(rgba(self.theme.muted)),
                                        &self.theme,
                                        kit::ButtonKind::Ghost,
                                        kit::ButtonSize::Compact,
                                    )
                                    .on_click(cx.listener(|this, _event, _window, cx| {
                                        this.branch_input = None;
                                        this.branch_error = None;
                                        cx.notify();
                                    }))
                                    .child(self.tr("Cancel", "取消")),
                                ),
                        )
                        .when_some(self.branch_error.clone(), |this, error| {
                            this.child(div().text_color(rgba(self.theme.danger)).child(error))
                        })
                        .into_any_element(),
                );
            }
        }

        // Flatten the sections into owned rows. `uniform_list` below only
        // renders the visible slice, and the flattened model is cached until
        // the status/tree/collapse state changes, so resizing the editor does
        // not rebuild a tree for thousands of paths on every frame.
        let revision = self.git_rows_revision;
        let cached = {
            let cache = self.git_rows_cache.borrow();
            (cache.0 == revision).then(|| cache.1.clone())
        };
        let rows = match cached {
            Some(rows) => rows,
            None => {
                // Both of these are O(files); they only matter when the row
                // model is rebuilt, never on a plain repaint.
                let sections = snapshot.visible_sections(&options);
                let file_by_path: HashMap<&str, &GitFile> = status
                    .files
                    .iter()
                    .map(|file| (file.path.as_str(), file))
                    .collect();
                // Shared by every row of the model: the root a drop resolves
                // against, and the selection of each section.
                let drag_root: Rc<String> =
                    Rc::new(if let Some(remote) = self.remote_git.as_ref() {
                        remote.root.clone()
                    } else {
                        self.git
                            .as_ref()
                            .map(|repo| repo.root().to_string_lossy().into_owned())
                            .unwrap_or_default()
                    });
                let drag_remote = self.remote_git.is_some();
                let mut rows: Vec<GitPanelRow> = Vec::new();
                for section in &sections {
                    let kind = section.kind;
                    let open = !self.scm.is_collapsed(kind);
                    let files: Vec<&GitFile> = section
                        .resources
                        .iter()
                        .filter_map(|resource| file_by_path.get(resource.path.as_str()).copied())
                        .collect();
                    rows.push(GitPanelRow::Section {
                        kind,
                        count: section.count(),
                        empty: files.is_empty(),
                        open,
                    });
                    if !open {
                        continue;
                    }
                    if files.is_empty() {
                        rows.push(GitPanelRow::Empty);
                        continue;
                    }
                    // Built once per section and shared by every row: shift-click
                    // used to clone the whole path list for each visible row on
                    // every frame.
                    let ordered: Rc<Vec<String>> = Rc::new(
                        section
                            .resources
                            .iter()
                            .map(|resource| resource.path.clone())
                            .collect(),
                    );
                    let selected: Rc<Vec<String>> = Rc::new(self.scm.paths_in(kind));
                    let selection_label = (selected.len() > 1)
                        .then(|| format!("{} {}", selected.len(), self.tr("items", "项")));
                    let file_drag = |path: &str, name: &str| {
                        let (paths, label) = if self.scm.is_selected(kind, path) {
                            (selected.clone(), selection_label.clone())
                        } else {
                            (Rc::new(vec![path.to_string()]), None)
                        };
                        Rc::new(FileDrag {
                            remote: drag_remote,
                            root: drag_root.clone(),
                            paths,
                            label: label.unwrap_or_else(|| name.to_string()),
                        })
                    };
                    if tree_view {
                        for row in git_tree_rows(&files, kind.id(), &self.git_tree_collapsed) {
                            match row {
                                GitTreeRow::Dir {
                                    depth,
                                    name,
                                    key,
                                    path_prefix,
                                    count,
                                    collapsed,
                                } => rows.push(GitPanelRow::Folder {
                                    section: kind,
                                    depth,
                                    name,
                                    key,
                                    path_prefix,
                                    count,
                                    collapsed,
                                    ordered: ordered.clone(),
                                }),
                                GitTreeRow::File { depth, name, file } => {
                                    let drag = file_drag(&file.path, &name);
                                    rows.push(GitPanelRow::File {
                                        section: kind,
                                        depth,
                                        name,
                                        ids: GitRowIds::new(kind, &file.path),
                                        file: Rc::new(file.clone()),
                                        badge: self.file_badge(file),
                                        ordered: ordered.clone(),
                                        drag,
                                    })
                                }
                            }
                        }
                    } else {
                        for file in files {
                            let drag = file_drag(&file.path, &file.path);
                            rows.push(GitPanelRow::File {
                                section: kind,
                                depth: 0,
                                name: file.path.clone(),
                                ids: GitRowIds::new(kind, &file.path),
                                file: Rc::new(file.clone()),
                                badge: self.file_badge(file),
                                ordered: ordered.clone(),
                                drag,
                            });
                        }
                    }
                }
                let rows = Rc::new(rows);
                *self.git_rows_cache.borrow_mut() = (revision, rows.clone());
                rows
            }
        };
        let row_count = rows.len();
        let processor_scroll = scroll.clone();
        let processor = cx.processor(move |this, range: Range<usize>, window, cx| {
            let mut items = Vec::with_capacity(range.len());
            // Derived from the pointer, not from per-row listeners: only the
            // row under it builds its action buttons.
            let hover = this
                .git_hovered_row(&processor_scroll, window)
                .filter(|index| *index < row_count);
            for index in range {
                if let Some(row) = rows.get(index) {
                    items.push(this.render_git_panel_row(row, index, hover, cx));
                } else {
                    items.push(div().h(px(LIST_ROW_HEIGHT)).into_any_element());
                }
            }
            items
        });

        let mut graph_rows: Vec<AnyElement> = Vec::new();
        if !self.git_graph_open {
            // Collapsed: the consumer below only mounts these rows when open,
            // so building them here would be pure waste on every frame.
        } else if self.git_log.is_empty() {
            graph_rows.push(
                div()
                    .px_3()
                    .py_2()
                    .text_xs()
                    .text_color(rgba(self.theme.faint))
                    .child(self.tr("No commits", "没有提交"))
                    .into_any_element(),
            );
        } else {
            for commit in &self.git_log {
                let hash = commit.hash.clone();
                let hash_for_click = hash.clone();
                let subject = commit.subject.clone();
                let date = commit.date.clone();
                // A graph row is one fixed-height line: the subject is painted
                // on a single line and elided at the row's remaining width, so
                // a long message can never wrap over the date of the next row.
                // The full message is the row's hover tooltip instead.
                let tooltip_text = subject.clone();
                let tooltip_theme = self.theme.clone();
                graph_rows.push(
                    kit::row(
                        div().id(SharedString::from(format!("git-commit-{hash}"))),
                        &self.theme,
                        kit::RowProps {
                            padding_left: 12.0,
                            ..kit::RowProps::list()
                        },
                    )
                    .on_click(cx.listener(move |this, _event, window, cx| {
                        this.open_commit(hash_for_click.clone(), window, cx);
                    }))
                    .tooltip(move |_window, cx| {
                        // Built on hover only: the message is cloned once per
                        // tooltip, not once per row per frame.
                        let lines = vec![tooltip_text.clone()];
                        cx.new(|_| TextTooltip::new(tooltip_theme.clone(), lines))
                            .into()
                    })
                    .child(
                        div()
                            .w(px(8.0))
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(rgba(self.theme.accent))
                            .child("●"),
                    )
                    .child(
                        div()
                            .w(px(64.0))
                            .flex_shrink_0()
                            .whitespace_nowrap()
                            .text_xs()
                            .text_color(rgba(self.theme.accent))
                            .child(hash),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            // `truncate()` (nowrap) does not elide in GPUI
                            // 0.2.2: a nowrap text is measured once at its
                            // natural width, so the row would hard-clip the
                            // last glyph. One clamped line with an explicit
                            // ellipsis is re-shaped at the final width and
                            // shows "…" instead.
                            .line_clamp(1)
                            .text_ellipsis()
                            .text_xs()
                            .text_color(rgba(self.theme.text))
                            .child(subject),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_xs()
                            .whitespace_nowrap()
                            .text_color(rgba(self.theme.muted))
                            .child(date),
                    )
                    .into_any_element(),
                );
            }
        }

        let graph_header = div()
            .id("git-graph-header")
            .px_2()
            .py_1()
            .border_t_1()
            .border_color(rgba(self.theme.border))
            .flex()
            .items_center()
            .gap_1()
            .text_color(rgba(self.theme.muted))
            .on_click(cx.listener(|this, _event, _window, cx| {
                this.git_graph_open = !this.git_graph_open;
                cx.notify();
            }))
            .child(div().w(px(12.0)).child(if graph_open { "▾" } else { "▸" }))
            .child(
                div()
                    .flex_1()
                    .text_xs()
                    .text_color(rgba(self.theme.text_secondary))
                    .child(format!(
                        "{} · {}",
                        self.tr("GRAPH", "提交图"),
                        self.git_log.len()
                    )),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgba(self.theme.faint))
                    .child(if graph_open {
                        self.tr("collapse", "收起")
                    } else {
                        self.tr("expand", "展开")
                    }),
            );

        let mut stash_rows: Vec<AnyElement> = Vec::new();
        // Collapsed stashes only paint their header; skip building the rows.
        for stash in self.git_stashes.iter().filter(|_| self.git_stashes_open) {
            let index = stash.index;
            let name = stash.name.clone();
            let date = stash.date.clone();
            let open_commit = stash.commit.clone();
            let apply_commit = stash.commit.clone();
            let pop_commit = stash.commit.clone();
            let drop_commit = stash.commit.clone();
            stash_rows.push(
                kit::row(
                    div().id(SharedString::from(format!("git-stash-{index}"))),
                    &self.theme,
                    kit::RowProps {
                        padding_left: 12.0,
                        ..kit::RowProps::list()
                    },
                )
                .on_click(cx.listener(move |this, _event, _window, cx| {
                    this.open_stash(open_commit.clone(), cx);
                }))
                .child(
                    div()
                        .flex_1()
                        .truncate()
                        .text_color(rgba(self.theme.text))
                        .child(name),
                )
                .child(div().text_color(rgba(self.theme.faint)).child(date))
                .child(
                    kit::row_action(
                        div().id(SharedString::from(format!("git-stash-apply-{index}"))),
                        &self.theme,
                        kit::ActionTone::Accent,
                    )
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        cx.stop_propagation();
                        this.apply_stash(apply_commit.clone(), false, cx);
                    }))
                    .child("apply"),
                )
                .child(
                    kit::row_action(
                        div().id(SharedString::from(format!("git-stash-pop-{index}"))),
                        &self.theme,
                        kit::ActionTone::Accent,
                    )
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        cx.stop_propagation();
                        this.apply_stash(pop_commit.clone(), true, cx);
                    }))
                    .child("pop"),
                )
                .child(
                    kit::row_action(
                        div().id(SharedString::from(format!("git-stash-drop-{index}"))),
                        &self.theme,
                        kit::ActionTone::Danger,
                    )
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        cx.stop_propagation();
                        this.drop_stash(drop_commit.clone(), cx);
                    }))
                    .child("drop"),
                )
                .into_any_element(),
            );
        }
        let stash_count = self.git_stashes.len();
        let stashes_open = self.git_stashes_open;

        let error = self.git_error.clone();
        div()
            .flex_1()
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(top)
            .child(
                div()
                    .p_2()
                    .border_b_1()
                    .border_color(rgba(self.theme.border))
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .text_xs()
                                    .text_color(rgba(self.theme.faint))
                                    .child(format!(
                                        "{} ({})",
                                        self.tr(
                                            "Message · Ctrl+Enter to commit",
                                            "提交信息 · Ctrl+Enter 提交"
                                        ),
                                        branch
                                    )),
                            )
                            .child(
                                kit::row_action(
                                    div().id("git-amend"),
                                    &self.theme,
                                    if self.git_amend {
                                        kit::ActionTone::Accent
                                    } else {
                                        kit::ActionTone::Muted
                                    },
                                )
                                .when(self.git_amend, |this| this.bg(rgba(self.theme.accent_bg)))
                                .on_click(cx.listener(|this, _event, _window, cx| {
                                    this.git_amend = !this.git_amend;
                                    cx.notify();
                                }))
                                .child("amend"),
                            )
                            .when(self.settings.scm.always_sign_off, |this| {
                                this.child(
                                    div()
                                        .text_xs()
                                        .text_color(rgba(self.theme.muted))
                                        .child("sign-off"),
                                )
                            }),
                    )
                    .child(self.git_message.clone())
                    .when(self.settings.scm.input_validation, |this| {
                        let message = self.git_message.read(cx).value().trim().to_string();
                        this.when_some(
                            validate_commit_message(
                                &message,
                                self.settings.scm.input_validation_length,
                                self.settings.scm.input_validation_subject_length,
                            ),
                            |this, validation| {
                                this.child(
                                    div()
                                        .text_xs()
                                        .text_color(rgba(match validation.severity {
                                            ValidationSeverity::Error => self.theme.danger,
                                            ValidationSeverity::Warning => self.theme.warn,
                                            ValidationSeverity::Info => self.theme.muted,
                                        }))
                                        .child(validation.message),
                                )
                            },
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .h(px(30.0))
                            .w_full()
                            .overflow_hidden()
                            .rounded(px(self.theme.metrics().radius_md))
                            .border_1()
                            .border_color(rgba(self.theme.accent_border_strong))
                            .bg(rgba(self.theme.accent_bg))
                            .child(
                                kit::row_action(
                                    div()
                                        .id("git-commit")
                                        .flex_1()
                                        .h_full()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .gap_1(),
                                    &self.theme,
                                    kit::ActionTone::Accent,
                                )
                                .on_click(cx.listener(|this, _event, _window, cx| {
                                    this.git_commit(cx);
                                }))
                                .child("✓")
                                .child(self.tr("Commit", "提交")),
                            )
                            .child(
                                div()
                                    .w(px(1.0))
                                    .h_full()
                                    .bg(rgba(self.theme.accent_border_strong)),
                            )
                            .child(
                                kit::row_action(
                                    div()
                                        .id("git-commit-menu")
                                        .w(px(30.0))
                                        .h_full()
                                        .flex()
                                        .items_center()
                                        .justify_center(),
                                    &self.theme,
                                    kit::ActionTone::Accent,
                                )
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, event: &MouseDownEvent, window, cx| {
                                        cx.stop_propagation();
                                        this.open_context_menu(
                                            ContextMenuTarget::GitCommit,
                                            f32::from(event.position.x),
                                            f32::from(event.position.y),
                                            window,
                                            cx,
                                        );
                                    }),
                                )
                                .child("▾"),
                            ),
                    ),
            )
            .when(picking_branch && !branch_rows.is_empty(), |this| {
                this.child(
                    div()
                        .id("git-branches")
                        // The picker is sized by its branches, not by a
                        // constant: `flex_initial` takes the content height
                        // and the change list below receives whatever is
                        // left, so a short list leaves no dead gap and a long
                        // one fills the panel and scrolls instead of being
                        // clipped at a fixed height. `min_h(0)` lets the
                        // container shrink (to scroll) when the panel is
                        // shorter than the branch list, and the rows keep
                        // their 26 px height through `kit::row`.
                        .flex_initial()
                        .min_h(px(0.0))
                        .overflow_y_scroll()
                        .flex()
                        .flex_col()
                        .children(branch_rows),
                )
            })
            .when(picking_branch, |this| {
                this.child(
                    div()
                        .id("git-branch-footer")
                        .flex_shrink_0()
                        .flex()
                        .flex_col()
                        .children(branch_footer),
                )
            })
            .child(
                div()
                    .on_children_prepainted(move |bounds, _window, _cx| {
                        // Absolute list bounds for the hover derivation. Set
                        // during prepaint, so it must not re-enter the entity.
                        if let Some(bounds) = bounds.first() {
                            git_list_bounds.set(Some(*bounds));
                        }
                    })
                    .id("git-scroll")
                    .flex_1()
                    .min_h(px(0.0))
                    .track_focus(&self.git_focus)
                    .child(
                        uniform_list("git-rows", row_count, processor)
                            .size_full()
                            .track_scroll(&scroll),
                    ),
            )
            .when(pinned, |this| this.child(graph_header))
            .when(pinned && graph_open, |this| {
                this.child(
                    div()
                        .id("git-graph-scroll")
                        .flex_shrink_0()
                        .max_h(px(220.0))
                        .overflow_y_scroll()
                        .flex()
                        .flex_col()
                        .children(graph_rows),
                )
            })
            .when(pinned && (stash_count > 0 || stashes_open), |this| {
                this.child(
                    div()
                        .id("git-stash-header")
                        .px_2()
                        .py_1()
                        .border_t_1()
                        .border_color(rgba(self.theme.border))
                        .flex()
                        .items_center()
                        .gap_1()
                        .text_color(rgba(self.theme.muted))
                        .on_click(cx.listener(|this, _event, _window, cx| {
                            this.git_stashes_open = !this.git_stashes_open;
                            cx.notify();
                        }))
                        .child(
                            div()
                                .w(px(12.0))
                                .child(if stashes_open { "▾" } else { "▸" }),
                        )
                        .child(
                            div()
                                .flex_1()
                                .text_xs()
                                .text_color(rgba(self.theme.text_secondary))
                                .child(format!("{} · {stash_count}", self.tr("STASHES", "储藏"))),
                        ),
                )
                .when(stashes_open, |this| {
                    this.child(
                        div()
                            .id("git-stash-scroll")
                            .flex_shrink_0()
                            .max_h(px(160.0))
                            .overflow_y_scroll()
                            .flex()
                            .flex_col()
                            .children(stash_rows),
                    )
                })
            })
            .when(error.is_some(), |this| {
                this.child(
                    div()
                        .px_2()
                        .py_1()
                        .text_xs()
                        .text_color(rgba(self.theme.danger))
                        .child(error.clone().unwrap_or_default()),
                )
            })
            .into_any_element()
    }
    /// Replace the Git status and invalidate the cached FILES row model:
    /// its badges are derived from this snapshot. A refresh that produced an
    /// identical status does not bump the revision, so the row model, the FILES
    /// badges and the quick-diff baseline are not invalidated for nothing.
    fn set_git_status(&mut self, status: Option<GitStatus>) {
        if self.git_status == status {
            return;
        }
        self.git_status = status;
        self.git_status_revision = self.git_status_revision.wrapping_add(1);
    }

    /// Refresh Git for a pane/tab/workspace switch without blocking the UI.
    ///
    /// This used to run `GitRepo::new` plus status, branches, the detailed
    /// branch list, the log and the stash list synchronously: six to eight
    /// `git` processes, measured at about 450 ms on Windows. Only the cheap
    /// context selection (which repository, which remote connection) happens
    /// here; the repository work runs on a worker and lands only if no newer
    /// switch has superseded it. Branch, log and stash are fetched only while
    /// the GIT panel is visible, because only that panel paints them.
    pub(super) fn sync_git_async(&mut self, cx: &mut Context<Self>) {
        let active_remote = self.workspace_remote_git();
        let context_key = active_remote
            .as_ref()
            .map(|remote| format!("remote:{}", remote.root))
            .or_else(|| {
                self.workspaces
                    .active_local_root()
                    .map(|root| format!("local:{}", root.display()))
            })
            .unwrap_or_default();
        if self.git_context_key != context_key {
            self.git_context_key = context_key;
            self.git_context_generation = self.git_context_generation.wrapping_add(1);
        }

        // A context switch supersedes any in-flight refresh, whether it came
        // from a save or from an earlier activation. Local mutations are only
        // invalidated above when their repository identity changes.
        self.git_async_generation = self.git_async_generation.wrapping_add(1);
        self.remote_git_generation = self.remote_git_generation.wrapping_add(1);

        if let Some(remote) = active_remote {
            self.remote_git = Some(remote);
            self.git = None;
            self.set_git_status(None);
            self.git_error = None;
            self.sync_scm_snapshot();
            // The dock rail's change badge is visible even while the GIT panel
            // is closed, so status has to refresh independently of its details.
            self.refresh_remote_git(cx);
            return;
        }
        self.remote_git = None;
        if self.is_remote() {
            // Without an active remote pane there is nothing to run
            // `git -C` against; never fall through to a local repository.
            self.git = None;
            self.set_git_status(None);
            self.git_error = None;
            self.sync_scm_snapshot();
            return;
        }
        let Some(root) = self.workspaces.active_local_root() else {
            self.git = None;
            self.set_git_status(None);
            self.git_error = Some(self.tr("no workspace", "没有工作区").to_string());
            self.sync_scm_snapshot();
            return;
        };

        // A pane switch never changes the local repository root, so an
        // already-open `GitRepo` can be reused instead of re-running
        // `rev-parse` on the UI thread. The panel-visible flag decides whether
        // the three extra detail commands run; a Quick Diff recompute is only
        // worth its own subprocess when the panel that asked for them is open.
        let details = self.git_panel_visible();
        let start = match self.git.clone() {
            Some(repo) => LocalGitStart::Existing(repo),
            None => LocalGitStart::Open(root.to_path_buf()),
        };
        self.spawn_local_git_refresh(
            start,
            GitRefreshOptions {
                details,
                clear_on_error: true,
                quick_diff: details,
            },
            cx,
        );
    }

    /// Opening the GIT panel needs branches, the commit graph and stashes in
    /// addition to status, but the click must not block on them.
    pub(super) fn refresh_git_visible_async(&mut self, cx: &mut Context<Self>) {
        if self.remote_git.is_some() {
            self.refresh_remote_git(cx);
            return;
        }
        if self.is_remote() {
            return;
        }
        let Some(repo) = self.git.clone() else {
            return;
        };
        self.git_async_generation = self.git_async_generation.wrapping_add(1);
        self.spawn_local_git_refresh(
            LocalGitStart::Existing(repo),
            GitRefreshOptions {
                details: true,
                clear_on_error: true,
                quick_diff: true,
            },
            cx,
        );
    }

    /// Run one local repository refresh on a worker thread and apply the
    /// result unless a newer generation superseded it. The caller must bump
    /// `git_async_generation` first; the value captured here is the ticket
    /// this refresh has to present on landing.
    fn spawn_local_git_refresh(
        &mut self,
        start: LocalGitStart,
        options: GitRefreshOptions,
        cx: &mut Context<Self>,
    ) {
        let generation = self.git_async_generation;
        let (tx, rx) = async_channel::bounded(1);
        let submitted = self.local_git_worker.submit(move || {
            let repo = match start {
                LocalGitStart::Existing(repo) => Ok(repo),
                LocalGitStart::Open(root) => GitRepo::new(root),
            };
            let result = repo
                .map(|repo| {
                    let status = repo.status();
                    let details = options.details.then(|| LocalGitDetails {
                        branches: repo.branches().unwrap_or_default(),
                        branch_details: repo.branches_detailed().unwrap_or_default(),
                        log: repo.log(15).unwrap_or_default(),
                        stashes: repo.stash_list().unwrap_or_default(),
                    });
                    LocalGitRefresh {
                        repo,
                        status,
                        details,
                    }
                })
                .map_err(|error| error.to_string());
            let _ = tx.send_blocking(result);
        });
        if !submitted {
            self.git_error = Some("local Git worker is unavailable".to_string());
            cx.notify();
            return;
        }
        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.recv().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                if this.git_async_generation != generation {
                    return;
                }
                match result {
                    Ok(refresh) => {
                        this.git = Some(refresh.repo);
                        let status_ok = match refresh.status {
                            Ok(status) => {
                                this.set_git_status(Some(status));
                                this.git_error = None;
                                true
                            }
                            Err(error) => {
                                if options.clear_on_error {
                                    this.set_git_status(None);
                                }
                                this.git_error = Some(error.to_string());
                                false
                            }
                        };
                        if let Some(details) = refresh.details {
                            this.git_branches = details.branches;
                            this.git_branch_details = details.branch_details;
                            this.git_log = details.log;
                            this.git_stashes = details.stashes;
                        }
                        this.sync_scm_snapshot();
                        if status_ok {
                            this.close_stale_git_views(cx);
                            if options.quick_diff {
                                this.refresh_quick_diff(cx);
                            }
                        }
                    }
                    Err(error) => {
                        this.git = None;
                        this.set_git_status(None);
                        this.git_error = Some(error);
                        this.sync_scm_snapshot();
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Branch list, commit graph and stash list are painted only by the GIT
    /// panel; nothing else reads them.
    fn git_panel_visible(&self) -> bool {
        git_panel_visible(self.show_dock, self.dock_tab)
    }

    /// Settings that affect SCM grouping. Kept in one place so the UI and the
    /// snapshot always agree.
    pub(super) fn scm_options(&self) -> ScmOptions {
        let untracked = match self.settings.scm.untracked_changes {
            UntrackedChanges::Mixed => UntrackedMode::Mixed,
            UntrackedChanges::Separate => UntrackedMode::Separate,
            UntrackedChanges::Hidden => UntrackedMode::Hidden,
        };
        ScmOptions {
            untracked,
            open_diff_on_click: self.settings.scm.open_diff_on_click,
            always_show_staged: self.settings.scm.always_show_staged,
        }
    }

    /// Rebuild the SCM view model from the last Git status. Called after every
    /// status refresh so the panel never renders a stale grouping.
    pub(super) fn sync_scm_snapshot(&mut self) {
        let options = self.scm_options();
        match self.git_status.as_ref() {
            Some(status) => {
                let snapshot = ScmSnapshot::from_status(status, &options);
                self.scm.set_snapshot(snapshot);
            }
            None => self.scm = ScmViewState::default(),
        }
        self.git_rows_revision = self.git_rows_revision.wrapping_add(1);
    }

    /// Debounced refresh after an editor save. Several files can be saved in
    /// one autosave pass; only the last refresh should run.
    pub(super) fn schedule_git_refresh(&mut self, cx: &mut Context<Self>) {
        self.git_refresh_generation = self.git_refresh_generation.wrapping_add(1);
        let generation = self.git_refresh_generation;
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(250))
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.git_refresh_generation == generation {
                    this.refresh_git_async(cx);
                }
            });
        })
        .detach();
    }

    /// Save-triggered refresh. Git status is a blocking subprocess, so it runs
    /// on a worker thread; a generation counter discards stale results.
    pub(super) fn refresh_git_async(&mut self, cx: &mut Context<Self>) {
        if self.remote_git.is_some() {
            self.refresh_remote_git(cx);
            return;
        }
        let Some(repo) = self.git.clone() else {
            return;
        };
        self.git_async_generation = self.git_async_generation.wrapping_add(1);
        self.spawn_local_git_refresh(
            LocalGitStart::Existing(repo),
            GitRefreshOptions {
                details: false,
                clear_on_error: false,
                quick_diff: true,
            },
            cx,
        );
    }

    pub(super) fn refresh_git(&mut self, cx: &mut Context<Self>) {
        // Status, branches, the detailed branch list, the log and the stash
        // list are five `git` subprocesses -- about 450 ms on Windows -- and
        // this ran them on the UI thread at the end of every action (stage,
        // unstage, discard, commit, hunk operations). It takes the same worker
        // path activation uses; the generation ticket keeps a late result from
        // overwriting a newer one.
        self.git_async_generation = self.git_async_generation.wrapping_add(1);
        if self.remote_git.is_some() {
            self.refresh_remote_git(cx);
            return;
        }
        if self.is_remote() {
            // Without an active remote pane there is nothing to run `git -C`
            // against; never fall through to a local repository.
            cx.notify();
            return;
        }
        let start = match self.git.clone() {
            Some(repo) => LocalGitStart::Existing(repo),
            // A refresh can arrive before the repository was opened (the
            // first action after a workspace switch). Open it on the worker
            // instead of skipping the refresh, which would leave the panel
            // empty until the next action.
            None => match self.workspaces.active_local_root() {
                Some(root) => LocalGitStart::Open(root.to_path_buf()),
                None => {
                    cx.notify();
                    return;
                }
            },
        };
        // Branch, log and stash are painted only by the GIT panel, which asks
        // for them again when it opens.
        let details = self.git_panel_visible();
        self.spawn_local_git_refresh(
            start,
            GitRefreshOptions {
                details,
                clear_on_error: false,
                quick_diff: true,
            },
            cx,
        );
    }

    pub(super) fn refresh_remote_git(&mut self, cx: &mut Context<Self>) {
        let Some(remote) = self.remote_git.clone() else {
            return;
        };
        let details = self.git_panel_visible();
        self.remote_git_generation += 1;
        let generation = self.remote_git_generation;
        let root = remote.root.clone();
        let root_for_task = root.clone();
        let root_for_update = root.clone();
        let (tx, rx) = async_channel::bounded(1);
        runtime::runtime().spawn(async move {
            let status_command = remote_shell(&cob_gitcmd::status(&root_for_task));
            let branch_command = remote_shell(&cob_gitcmd::branch_list(&root_for_task));
            let log_command = remote_shell(&cob_gitcmd::log(&root_for_task, 15));
            let status = remote
                .control
                .exec(&status_command, Duration::from_secs(8), 2 * 1024 * 1024)
                .await;
            let branches = if details {
                Some(
                    remote
                        .control
                        .exec(&branch_command, Duration::from_secs(8), 512 * 1024)
                        .await,
                )
            } else {
                None
            };
            let log = if details {
                Some(
                    remote
                        .control
                        .exec(&log_command, Duration::from_secs(8), 1024 * 1024)
                        .await,
                )
            } else {
                None
            };
            let _ = tx.send((status, branches, log)).await;
        });
        cx.spawn(async move |this, cx| {
            let Ok((status, branches, log)) = rx.recv().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                if this.remote_git_generation != generation {
                    return;
                }
                let mut status_refreshed = false;
                match status {
                    Ok(output)
                        if output.exit_status == Some(0)
                            && !output.rejected
                            && !output.timed_out =>
                    {
                        this.set_git_status(Some(parse_status(
                            &output.stdout_text(),
                            PathBuf::from(&root_for_update),
                        )));
                        this.sync_scm_snapshot();
                        status_refreshed = true;
                        if output.stderr.is_empty() {
                            this.git_error = None;
                        } else {
                            this.git_error = Some(output.stderr_text());
                        }
                    }
                    Ok(output) => {
                        let error = output.stderr_text();
                        this.git_error = Some(if error.is_empty() {
                            "remote git command failed".to_string()
                        } else {
                            error
                        });
                        // The previous snapshot belongs to the old root; keep
                        // it out of the panel while the error is shown.
                        this.set_git_status(None);
                        this.sync_scm_snapshot();
                    }
                    Err(error) => this.git_error = Some(format!("{error:#}")),
                }
                // A non-Git directory exits non-zero with a message on stderr.
                // Parsing that empty stdout would show a clean repository.
                if let Some(branches) = branches {
                    if let Ok(output) = branches {
                        if output.exit_status == Some(0) && !output.rejected && !output.timed_out {
                            this.git_branches = parse_branches(&output.stdout_text());
                        }
                    }
                }
                if let Some(log) = log {
                    if let Ok(output) = log {
                        if output.exit_status == Some(0) && !output.rejected && !output.timed_out {
                            this.git_log = parse_log(&output.stdout_text());
                        }
                    }
                }
                if status_refreshed {
                    this.close_stale_git_views(cx);
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Debounce a gutter refresh after an edit.
    ///
    /// The marks now compare the buffer with the index copy, so they can follow
    /// typing; the delay keeps a burst of keystrokes to one recompute.
    pub(super) fn schedule_quick_diff(&mut self, cx: &mut Context<Self>) {
        self.quick_diff_schedule = self.quick_diff_schedule.wrapping_add(1);
        let generation = self.quick_diff_schedule;
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(120))
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.quick_diff_schedule == generation {
                    this.refresh_quick_diff(cx);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Recompute gutter marks for the active editor from the index copy of the
    /// file. Quick Diff is local-only; remote panes fall back to the diff tab.
    ///
    /// This used to run `git diff -U0` for the active file — a subprocess on
    /// the UI thread, once per save and again when the debounced refresh
    /// landed. Like VS Code's quick diff it now compares the live buffer
    /// against the index copy: the baseline is fetched once per index change
    /// (on a worker) and the line diff is pure, so a save or a tab switch costs
    /// no subprocess. `QUICK_DIFF_MAX_BYTES` bounds the worst case.
    pub(super) fn refresh_quick_diff(&mut self, cx: &mut Context<Self>) {
        let Some(file) = self.active_file() else {
            return;
        };
        if file.remote.is_some() || file.diff.is_some() || file.binary {
            return;
        }
        let path = file.path.clone();
        let version = file.version;
        let text_len = file.text.len();
        let status_revision = self.git_status_revision;
        if self.quick_diff_key.as_ref() == Some(&(path.clone(), version, status_revision)) {
            return;
        }
        if text_len > QUICK_DIFF_MAX_BYTES {
            // Diffing a buffer this large would cost more than the marks are
            // worth, and the LCS budget would fall back to the greedy matcher
            // anyway. Remember the key so this is not retried per frame.
            self.quick_diff_key = Some((path.clone(), version, status_revision));
            self.quick_diff_marks.remove(&path);
            return;
        }
        let baseline_current = self.quick_diff_baseline.as_ref().is_some_and(|baseline| {
            baseline.path == path && baseline.status_revision == status_revision
        });
        if !baseline_current {
            self.request_quick_diff_baseline(path, cx);
            return;
        }
        let baseline = self
            .quick_diff_baseline
            .as_ref()
            .and_then(|baseline| baseline.text.clone());
        let Some(file) = self.active_file() else {
            return;
        };
        let marks = match baseline {
            Some(baseline) => quick_diff_marks(&baseline, &file.text),
            None => Vec::new(),
        };
        self.quick_diff_marks.insert(path.clone(), marks);
        self.quick_diff_key = Some((path, version, status_revision));
    }

    /// Read the index copy of `path` on a worker. The marks are recomputed when
    /// it lands; one fetch serves every edit until the index changes.
    fn request_quick_diff_baseline(&mut self, path: String, cx: &mut Context<Self>) {
        let Some(repo) = self.git.clone() else {
            self.quick_diff_marks.remove(&path);
            return;
        };
        self.quick_diff_generation = self.quick_diff_generation.wrapping_add(1);
        let generation = self.quick_diff_generation;
        let status_revision = self.git_status_revision;
        let (tx, rx) = async_channel::bounded(1);
        let requested = path.clone();
        std::thread::spawn(move || {
            let text = repo.index_text(&requested).ok().flatten();
            let _ = tx.send_blocking(text);
        });
        cx.spawn(async move |this, cx| {
            let Ok(text) = rx.recv().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                if this.quick_diff_generation != generation {
                    return;
                }
                this.quick_diff_baseline = Some(QuickDiffBaseline {
                    path,
                    status_revision,
                    text: text.map(Rc::from),
                });
                this.refresh_quick_diff(cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Close Git views whose changes no longer exist, for example after the
    /// user committed and pushed a file that was open in a diff tab. Leaving
    /// the stale tab around invites reverting content that is already in the
    /// branch.
    pub(super) fn close_stale_git_views(&mut self, cx: &mut Context<Self>) {
        let Some(status) = self.git_status.clone() else {
            return;
        };
        let root = status.root.clone();
        let active_remote = self.remote_git.is_some();

        if let Some(hunks) = self.hunks.as_ref() {
            if hunks.repo_root == root
                && hunks.remote.is_some() == active_remote
                && git_side_is_stale(&status, &hunks.path, hunks.staged)
            {
                self.hunks = None;
            }
        }

        let mut stale = Vec::new();
        for (index, file) in self.editors.iter().enumerate() {
            let Some(view) = file.diff.as_ref() else {
                continue;
            };
            let view = view.borrow();
            if view.repo_root != root || view.remote.is_some() != active_remote {
                continue;
            }
            if git_side_is_stale(&status, &view.diff.path, view.diff.staged) {
                stale.push(index);
            }
        }
        if stale.is_empty() {
            return;
        }

        let active_removed = stale.contains(&self.active_editor);
        let removed_before = stale
            .iter()
            .filter(|&&index| index < self.active_editor)
            .count();
        for &index in stale.iter().rev() {
            self.editors.remove(index);
        }
        if self.editors.is_empty() {
            self.active_editor = 0;
            self.editor_fullscreen = false;
            self.focus_pending = self.layout.active().and_then(|tab| tab.active_pane.clone());
        } else {
            self.active_editor = self
                .active_editor
                .saturating_sub(removed_before)
                .min(self.editors.len() - 1);
            if active_removed {
                self.focus_editor_pending = true;
            }
        }
        cx.notify();
    }

    /// Remove an open side-by-side diff tab for `path`/`staged`. Used when a
    /// reload finds that the change being reviewed is gone.
    pub(super) fn remove_diff_tab(
        &mut self,
        path: &str,
        staged: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(index) = self.editors.iter().position(|file| {
            file.diff.as_ref().is_some_and(|view| {
                let view = view.borrow();
                view.diff.path == path && view.diff.staged == staged
            })
        }) else {
            return false;
        };
        let was_active = index == self.active_editor;
        self.editors.remove(index);
        if was_active {
            if self.editors.is_empty() {
                self.active_editor = 0;
                self.editor_fullscreen = false;
                self.focus_pending = self.layout.active().and_then(|tab| tab.active_pane.clone());
            } else {
                self.active_editor = self.active_editor.min(self.editors.len() - 1);
                self.focus_editor_pending = true;
            }
        } else if index < self.active_editor {
            self.active_editor -= 1;
        }
        cx.notify();
        true
    }

    pub(super) fn open_hunks(&mut self, path: String, staged: bool, cx: &mut Context<Self>) {
        if let Some(remote) = self.remote_git.clone() {
            let remote_for_view = remote.clone();
            let command = match cob_gitcmd::diff(&remote.root, &path, staged, PathPlatform::Posix) {
                Ok(command) => remote_shell(&command),
                Err(error) => {
                    self.git_error = Some(error.to_string());
                    cx.notify();
                    return;
                }
            };
            let path_for_update = path.clone();
            let (tx, rx) = async_channel::bounded(1);
            runtime::runtime().spawn(async move {
                let result = remote
                    .control
                    .exec(&command, Duration::from_secs(10), 2 * 1024 * 1024)
                    .await;
                let _ = tx.send(result).await;
            });
            cx.spawn(async move |this, cx| {
                let Ok(result) = rx.recv().await else {
                    return;
                };
                let _ = this.update(cx, |this, cx| {
                    match result {
                        Ok(output) => {
                            let hunks =
                                parse_hunks(&path_for_update, staged, &output.stdout_text());
                            this.hunks = Some(HunkView::new(
                                path_for_update,
                                staged,
                                hunks,
                                PathBuf::from(&remote_for_view.root),
                                Some(remote_for_view),
                            ));
                            this.hunk_selection = 0;
                            this.hunk_scroll.scroll_to_item(0);
                            this.git_error = None;
                        }
                        Err(error) => this.git_error = Some(format!("{error:#}")),
                    }
                    cx.notify();
                });
            })
            .detach();
            return;
        }
        let Some(repo) = self.git.as_ref() else {
            return;
        };
        let repo_root = repo.root().to_path_buf();
        match repo.diff_hunks(&path, staged) {
            Ok(hunks) => {
                self.hunks = Some(HunkView::new(path, staged, hunks, repo_root, None));
                self.hunk_selection = 0;
                self.hunk_scroll.scroll_to_item(0);
                self.git_error = None;
            }
            Err(error) => self.git_error = Some(error.to_string()),
        }
        cx.notify();
    }

    pub(super) fn apply_hunk(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(view) = self.hunks.as_ref() else {
            return;
        };
        let Some(hunk) = view.hunks.get(index).cloned() else {
            return;
        };
        let remote = view.remote.clone();
        if let Some(remote) = remote {
            // The patch and the index side come from the hunk, which was
            // parsed for this file and this diff.
            let patch = hunk.patch();
            let command = remote_shell(&cob_gitcmd::apply(&remote.root, true, hunk.staged()));
            let generation = self.remote_git_generation;
            let (tx, rx) = async_channel::bounded(1);
            runtime::runtime().spawn(async move {
                let result = remote
                    .control
                    .exec_with_stdin(
                        &command,
                        patch.as_bytes(),
                        Duration::from_secs(15),
                        1024 * 1024,
                    )
                    .await;
                let _ = tx.send(result).await;
            });
            cx.spawn(async move |this, cx| {
                let Ok(result) = rx.recv().await else {
                    return;
                };
                let _ = this.update(cx, |this, cx| {
                    if this.remote_git_generation != generation {
                        return;
                    }
                    match result {
                        Ok(output) if output.exit_status == Some(0) && !output.rejected => {
                            this.hunks = None;
                            this.git_error = None;
                            this.refresh_remote_git(cx);
                        }
                        Ok(output) => {
                            let error = output.stderr_text();
                            this.git_error = Some(if error.is_empty() {
                                "remote git apply failed".to_string()
                            } else {
                                error
                            });
                        }
                        Err(error) => this.git_error = Some(format!("{error:#}")),
                    }
                    cx.notify();
                });
            })
            .detach();
            return;
        }
        let Some(repo) = self.git.as_ref() else {
            return;
        };
        let repo = repo.clone();
        self.run_local_git_task(
            move || repo.stage_hunk(&hunk).map_err(|error| error.to_string()),
            |this, result, cx| match result {
                Ok(()) => {
                    this.hunks = None;
                    this.git_error = None;
                    this.refresh_git(cx);
                }
                Err(error) => this.git_error = Some(error),
            },
            cx,
        );
    }

    pub(super) fn git_stage(&mut self, path: String, cx: &mut Context<Self>) {
        self.git_stage_many(vec![path], cx);
    }

    /// Expand a selection with rename sources. A rename has two paths: the new
    /// one in the worktree and the deleted old one in the index; operating on
    /// the new path alone leaves the old index entry behind.
    fn rename_aware_paths(&self, paths: &[String]) -> Vec<String> {
        match self.git_status.as_ref() {
            Some(status) => with_rename_sources(status, paths),
            None => paths.to_vec(),
        }
    }

    pub(super) fn git_stage_many(&mut self, paths: Vec<String>, cx: &mut Context<Self>) {
        if paths.is_empty() {
            return;
        }
        let paths = self.rename_aware_paths(&paths);
        if let Some(remote) = self.remote_git.clone() {
            // `-A` mirrors the local `GitRepo::stage`: a plain `git add` fails
            // with "pathspec did not match" for a section that contains a
            // deletion and takes the whole section down with it.
            self.run_remote_git_paths(
                cob_gitcmd::stage_paths(&remote.root, &paths, PathPlatform::Posix),
                paths,
                cx,
            );
            return;
        }
        let Some(repo) = self.git.clone() else {
            return;
        };
        let task_paths = paths.clone();
        self.run_local_git_task(
            move || repo.stage(&task_paths).map_err(|error| error.to_string()),
            move |this, result, cx| match result {
                Ok(()) => {
                    this.git_error = None;
                    for path in &paths {
                        this.reload_open_diff(path, cx);
                    }
                    this.refresh_git(cx);
                }
                Err(error) => this.git_error = Some(error),
            },
            cx,
        );
    }

    pub(super) fn git_unstage(&mut self, path: String, cx: &mut Context<Self>) {
        self.git_unstage_many(vec![path], cx);
    }

    pub(super) fn git_unstage_many(&mut self, paths: Vec<String>, cx: &mut Context<Self>) {
        if paths.is_empty() {
            return;
        }
        let paths = self.rename_aware_paths(&paths);
        if let Some(remote) = self.remote_git.clone() {
            self.run_remote_git_paths(
                cob_gitcmd::unstage_paths(&remote.root, &paths, PathPlatform::Posix),
                paths,
                cx,
            );
            return;
        }
        let Some(repo) = self.git.clone() else {
            return;
        };
        let task_paths = paths.clone();
        self.run_local_git_task(
            move || repo.unstage(&task_paths).map_err(|error| error.to_string()),
            move |this, result, cx| match result {
                Ok(()) => {
                    this.git_error = None;
                    for path in &paths {
                        this.reload_open_diff(path, cx);
                    }
                    this.refresh_git(cx);
                }
                Err(error) => this.git_error = Some(error),
            },
            cx,
        );
    }

    pub(super) fn git_section_paths(&self, kind: ScmSectionKind) -> Vec<String> {
        self.scm
            .snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.section(kind))
            .map(|section| {
                section
                    .resources
                    .iter()
                    .map(|resource| resource.path.clone())
                    .collect()
            })
            .unwrap_or_default()
    }

    pub(super) fn git_stage_section(&mut self, kind: ScmSectionKind, cx: &mut Context<Self>) {
        let paths = self.git_section_paths(kind);
        self.git_stage_many(paths, cx);
    }

    pub(super) fn git_unstage_section(&mut self, kind: ScmSectionKind, cx: &mut Context<Self>) {
        let paths = self.git_section_paths(kind);
        self.git_unstage_many(paths, cx);
    }

    pub(super) fn git_discard(&mut self, path: String, cx: &mut Context<Self>) {
        let paths = self.rename_aware_paths(&[path.clone()]);
        let has_rename_source = paths.len() > 1;
        let untracked = self
            .git_status
            .as_ref()
            .and_then(|status| status.files.iter().find(|file| file.path == path))
            .is_some_and(|file| file.index == '?' || file.kind == "untracked");
        if let Some(remote) = self.remote_git.clone() {
            // SFTP has no recycle bin. `git clean -f` would destroy an
            // untracked file with no undo, so refuse when the user asked for
            // recoverable deletes; the FILES panel's delete flow states that
            // remote deletion is permanent before doing the same thing.
            if untracked && !has_rename_source && self.settings.scm.discard_untracked_to_trash {
                self.git_error = Some(self.tr(
                    "Remote deletion is permanent. Delete the file from FILES instead, or turn off “Discard untracked to trash” to allow git clean.",
                    "远程删除无法恢复。请改用 FILES 删除，或关闭“未跟踪文件丢弃到回收站”以允许 git clean。",
                ).to_string());
                cx.notify();
                return;
            }
            let command = remote_discard_command(&remote.root, &paths);
            match command {
                Ok(command) => self.run_remote_git_paths_raw(command, paths, cx),
                Err(error) => {
                    self.git_error = Some(error.to_string());
                    cx.notify();
                }
            }
            return;
        }
        // Trashing only the new side of a rename would leave the old side
        // deleted; let `repo.discard` restore both sides instead.
        if untracked && !has_rename_source && self.settings.scm.discard_untracked_to_trash {
            if let Some(fs) = self.fs.as_ref() {
                match fs.delete_to_trash(&path) {
                    Ok(DeleteOutcome::Recycled) => self
                        .file_undo
                        .push(FileUndo::Trashed { path: path.clone() }),
                    // A host without a reachable trash destroys the file, so
                    // there is nothing to undo.
                    Ok(DeleteOutcome::Permanent) => {}
                    Err(error) => {
                        self.git_error = Some(error.to_string());
                        cx.notify();
                        return;
                    }
                }
            }
            self.reload_tree(cx);
            self.refresh_local_inline_parent(&parent_path(&path), cx);
            self.refresh_git(cx);
            cx.notify();
            return;
        }
        let Some(repo) = self.git.clone() else {
            return;
        };
        let task_paths = paths.clone();
        self.run_local_git_task(
            move || repo.discard(&task_paths).map_err(|error| error.to_string()),
            move |this, result, cx| match result {
                Ok(()) => {
                    this.git_error = None;
                    for path in &paths {
                        this.reload_open_diff(path, cx);
                    }
                    this.refresh_git(cx);
                }
                Err(error) => this.git_error = Some(error),
            },
            cx,
        );
    }

    /// Discard a staged entry completely: unstage it and throw away the
    /// working-tree content as well, so the file returns to HEAD.
    pub(super) fn git_discard_staged(&mut self, path: String, cx: &mut Context<Self>) {
        let paths = self.rename_aware_paths(&[path.clone()]);
        if let Some(remote) = self.remote_git.clone() {
            let command = (|| -> Result<String, cob_gitcmd::GitCommandError> {
                let reset = cob_gitcmd::unstage_paths(&remote.root, &paths, PathPlatform::Posix)?;
                let discard = remote_discard_command(&remote.root, &paths)?;
                Ok(format!("{} && {}", remote_shell(&reset), discard))
            })();
            match command {
                Ok(command) => self.run_remote_git_paths_raw(command, paths, cx),
                Err(error) => {
                    self.git_error = Some(error.to_string());
                    cx.notify();
                }
            }
            return;
        }
        let Some(repo) = self.git.clone() else {
            return;
        };
        let task_paths = paths.clone();
        self.run_local_git_task(
            move || {
                repo.discard_staged(&task_paths)
                    .map_err(|error| error.to_string())
            },
            move |this, result, cx| match result {
                Ok(()) => {
                    this.git_error = None;
                    for path in &paths {
                        this.reload_open_diff(path, cx);
                    }
                    this.refresh_git(cx);
                }
                Err(error) => this.git_error = Some(error),
            },
            cx,
        );
    }

    /// Run the discard that the confirmation dialog is asking about.
    pub(super) fn confirm_discard(&mut self, cx: &mut Context<Self>) {
        let Some(pending) = self.pending_discard.take() else {
            return;
        };
        if pending.staged {
            self.git_discard_staged(pending.path, cx);
        } else {
            self.git_discard(pending.path, cx);
        }
        cx.notify();
    }

    /// Confirmation for the ↺ buttons: discarding throws work away, so it should
    /// never happen on a single stray click.
    pub(super) fn discard_modal(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(pending) = self.pending_discard.as_ref() else {
            return div().into_any_element();
        };
        let path = pending.path.clone();
        let staged = pending.staged;
        let file = self
            .git_status
            .as_ref()
            .and_then(|status| status.files.iter().find(|file| file.path == path));
        let untracked = file.is_some_and(|file| file.index == '?' || file.kind == "untracked");
        let added = file.is_some_and(|file| file.index == 'A');
        let remote = self.remote_git.is_some();
        let trash = !remote && untracked && self.settings.scm.discard_untracked_to_trash;
        let detail = if remote && (untracked || (staged && added)) {
            self.tr(
                "The file is permanently deleted from the remote host. This cannot be recovered.",
                "会从远程主机永久删除该文件，无法恢复。",
            )
        } else if staged && !added {
            self.tr(
                "The file is unstaged and restored to HEAD. These changes cannot be recovered.",
                "会取消暂存并把文件恢复到 HEAD，这些改动无法恢复。",
            )
        } else if untracked && trash {
            self.tr(
                "The file is moved to the Recycle Bin when available; otherwise it is permanently deleted. Ctrl+Z restores a recycled file.",
                "文件会移到回收站（不可用时永久删除）；已移到回收站的文件可用 Ctrl+Z 还原。",
            )
        } else if untracked || added {
            self.tr(
                "The file is permanently deleted. This cannot be recovered.",
                "文件会被永久删除，无法恢复。",
            )
        } else {
            self.tr(
                "The file is restored to HEAD. These changes cannot be recovered.",
                "会把文件恢复到 HEAD，这些改动无法恢复。",
            )
        };
        self.confirm_dialog(
            cx,
            420.0,
            vec![
                div()
                    .text_lg()
                    .font_weight(gpui::FontWeight::BOLD)
                    .child(self.tr("Discard changes?", "丢弃修改？"))
                    .into_any_element(),
                div()
                    .text_sm()
                    .text_color(rgba(self.theme.danger))
                    .child(path)
                    .into_any_element(),
                div()
                    .text_xs()
                    .text_color(rgba(self.theme.muted))
                    .child(detail)
                    .into_any_element(),
            ],
            "discard-cancel",
            self.tr("Cancel", "取消"),
            |this, _event, _window, cx| {
                this.pending_discard = None;
                cx.notify();
            },
            "discard-confirm",
            self.tr("Discard", "丢弃"),
            true,
            |this, _event, _window, cx| this.confirm_discard(cx),
        )
        .into_any_element()
    }
    /// Refresh an already-open side-by-side tab for `path` after a Git action
    /// changes its underlying content.
    pub(super) fn reload_open_diff(&mut self, path: &str, cx: &mut Context<Self>) {
        // Only refresh the tab that is actually on screen: replacing an
        // inactive tab through `set_active_file` would steal the user's focus.
        let found = self.active_file().and_then(|file| {
            file.diff.as_ref().and_then(|view| {
                let borrowed = view.borrow();
                if borrowed.diff.path == path {
                    Some((borrowed.diff.staged, borrowed.orig_path.clone()))
                } else {
                    None
                }
            })
        });
        if let Some((staged, orig)) = found {
            // Background refresh: update the tab without activating it or
            // recreating it if the user closed it meanwhile.
            self.load_diff_inner(path, orig.as_deref(), staged, None, None, cx);
        }
    }

    pub(super) fn commit_options(&self) -> CommitOptions {
        CommitOptions {
            amend: self.git_amend,
            sign_off: self.settings.scm.always_sign_off,
            all: false,
            no_verify: false,
            allow_empty: false,
        }
    }

    /// Validate the input before committing. Empty messages are errors; length
    /// hints are warnings shown under the input but do not block the commit.
    pub(super) fn commit_message_for_commit(&mut self, cx: &Context<Self>) -> Option<String> {
        let message = self.git_message.read(cx).value().trim().to_string();
        if self.settings.scm.input_validation
            && let Some(validation) = validate_commit_message(
                &message,
                self.settings.scm.input_validation_length,
                self.settings.scm.input_validation_subject_length,
            )
            && validation.severity == ValidationSeverity::Error
        {
            self.git_error = Some(validation.message);
            return None;
        }
        if message.is_empty() && !self.git_amend {
            self.git_error = Some(
                self.tr("commit message is empty", "提交信息为空")
                    .to_string(),
            );
            return None;
        }
        Some(message)
    }

    /// Apply smart commit and return the paths that must be staged, if any.
    pub(super) fn smart_commit_decision(&self) -> (SmartCommitPlan, Vec<String>) {
        let (Some(snapshot), Some(status)) = (self.scm.snapshot.as_ref(), self.git_status.as_ref())
        else {
            return (SmartCommitPlan::Nothing, Vec::new());
        };
        smart_commit_decision_from_status(
            snapshot,
            status,
            self.settings.scm.enable_smart_commit,
            matches!(
                self.settings.scm.smart_commit_changes,
                SmartCommitChanges::Tracked
            ),
        )
    }

    pub(super) fn git_commit(&mut self, cx: &mut Context<Self>) {
        let Some(message) = self.commit_message_for_commit(cx) else {
            cx.notify();
            return;
        };
        let options = self.commit_options();
        if let Some(remote) = self.remote_git.clone() {
            // The remote branch has to mirror the local one: stage exactly the
            // filtered paths (a bare `git add -u` would also stage resolved
            // conflicts) and run the post-commit action once the commit lands.
            let (plan, paths) = self.smart_commit_decision();
            match plan {
                SmartCommitPlan::NoStagedChanges => {
                    self.git_error = Some(
                        self.tr(
                            "no staged changes; enable smart commit or stage files first",
                            "没有已暂存的更改；请启用 smart commit 或先暂存文件",
                        )
                        .to_string(),
                    );
                    cx.notify();
                    return;
                }
                SmartCommitPlan::Nothing => {
                    self.git_error = Some(
                        self.tr("there are no changes to commit", "没有可提交的更改")
                            .to_string(),
                    );
                    cx.notify();
                    return;
                }
                _ => {}
            }
            let command =
                match remote_commit_command(&remote.root, plan, &paths, &options, &message) {
                    Ok(command) => command,
                    Err(error) => {
                        self.git_error = Some(error.to_string());
                        cx.notify();
                        return;
                    }
                };
            let post = self.settings.scm.post_commit_command;
            // Clear the message only after git accepted the commit: clearing
            // it up front lost the user's text on every failure.
            self.remote_git_run_with(command, cx, move |this, cx| {
                this.git_message.update(cx, |field, cx| field.clear(cx));
                this.git_amend = false;
                match post {
                    PostCommitCommand::Push | PostCommitCommand::Sync => {
                        this.git_remote(GitRemote::Push, cx);
                    }
                    PostCommitCommand::None => {}
                }
            });
            return;
        }
        let Some(repo) = self.git.clone() else {
            self.git_error = Some("not a git repository".to_string());
            cx.notify();
            return;
        };
        let post = self.settings.scm.post_commit_command;
        let scm_options = self.scm_options();
        let smart_commit = self.settings.scm.enable_smart_commit;
        let tracked_only = matches!(
            self.settings.scm.smart_commit_changes,
            SmartCommitChanges::Tracked
        );
        self.run_local_git_task(
            move || {
                run_local_commit(
                    &repo,
                    scm_options,
                    smart_commit,
                    tracked_only,
                    options,
                    &message,
                    post,
                )
            },
            move |this, result, cx| match result {
                Ok(LocalCommitOutcome::Committed { push_error }) => {
                    this.git_message.update(cx, |field, cx| field.clear(cx));
                    this.git_amend = false;
                    this.git_error = push_error;
                    this.refresh_git(cx);
                }
                Ok(LocalCommitOutcome::NoStagedChanges) => {
                    this.git_error = Some(
                        this.tr(
                            "no staged changes; enable smart commit or stage files first",
                            "没有已暂存的更改；请启用 smart commit 或先暂存文件",
                        )
                        .to_string(),
                    );
                }
                Ok(LocalCommitOutcome::Nothing) => {
                    this.git_error = Some(
                        this.tr("there are no changes to commit", "没有可提交的更改")
                            .to_string(),
                    );
                }
                Err(error) => this.git_error = Some(error),
            },
            cx,
        );
    }

    pub(super) fn git_commit_and_push(&mut self, cx: &mut Context<Self>) {
        let previous = self.settings.scm.post_commit_command;
        self.settings.scm.post_commit_command = PostCommitCommand::Push;
        self.git_commit(cx);
        // The post-commit setting is a preference, not a one-shot; keep it.
        self.settings.scm.post_commit_command = previous;
    }

    pub(super) fn switch_git_branch(&mut self, branch: String, cx: &mut Context<Self>) {
        if let Some(remote) = self.remote_git.clone() {
            self.show_branches = false;
            self.run_remote_git(cob_gitcmd::switch(&remote.root, &branch), cx);
            return;
        }
        let Some(repo) = self.git.clone() else {
            return;
        };
        self.run_local_git_task(
            move || {
                repo.switch_branch(&branch)
                    .map_err(|error| error.to_string())
            },
            |this, result, cx| match result {
                Ok(()) => {
                    this.git_error = None;
                    this.show_branches = false;
                    this.refresh_git(cx);
                }
                Err(error) => this.git_error = Some(error),
            },
            cx,
        );
    }

    /// Run the SCM Action Button: Commit, Publish, Sync or Continue.
    /// Push the current branch and set its upstream (`git push -u`).
    pub(super) fn git_publish(&mut self, cx: &mut Context<Self>) {
        let Some(snapshot) = self.scm.snapshot.clone() else {
            return;
        };
        let branch = snapshot.branch.clone();
        if branch.is_empty() {
            return;
        }
        if let Some(remote) = self.remote_git.clone() {
            self.run_remote_git(cob_gitcmd::push_upstream(&remote.root, &branch), cx);
        } else if let Some(repo) = self.git.clone() {
            let task_branch = branch.clone();
            self.run_local_git_task(
                move || {
                    repo.publish_branch(&task_branch)
                        .map(|output| {
                            let first = output.lines().next().unwrap_or("").trim();
                            (!first.is_empty()).then(|| first.to_string())
                        })
                        .map_err(|error| error.to_string())
                },
                |this, result, cx| {
                    this.git_error = match result {
                        Ok(message) => message,
                        Err(error) => Some(error),
                    };
                    this.refresh_git(cx);
                },
                cx,
            );
        }
    }

    pub(super) fn git_sync(&mut self, cx: &mut Context<Self>) {
        if let Some(remote) = self.remote_git.clone() {
            let command = cob_gitcmd::shell_and(
                &[
                    cob_gitcmd::pull(&remote.root),
                    cob_gitcmd::push(&remote.root),
                ],
                shq,
            );
            self.remote_git_run(command, cx);
            return;
        }
        let Some(repo) = self.git.clone() else {
            return;
        };
        self.run_local_git_task(
            move || {
                repo.pull()
                    .and_then(|_| repo.push())
                    .map(|output| {
                        let first = output.lines().next().unwrap_or("").trim();
                        (!first.is_empty()).then(|| first.to_string())
                    })
                    .map_err(|error| error.to_string())
            },
            |this, result, cx| {
                this.git_error = match result {
                    Ok(message) => message,
                    Err(error) => Some(error),
                };
                this.refresh_git(cx);
            },
            cx,
        );
    }

    pub(super) fn git_continue(&mut self, cx: &mut Context<Self>) {
        if self.remote_git.is_some() {
            let operation = self
                .git_status
                .as_ref()
                .map(|status| status.operation)
                .unwrap_or(GitOperation::None);
            if let Some(remote) = self.remote_git.clone() {
                let command = match operation {
                    GitOperation::Merge | GitOperation::None => {
                        cob_gitcmd::merge_continue(&remote.root)
                    }
                    GitOperation::Rebase => cob_gitcmd::rebase_continue(&remote.root),
                    GitOperation::CherryPick => cob_gitcmd::cherry_pick_continue(&remote.root),
                    GitOperation::Revert => cob_gitcmd::revert_continue(&remote.root),
                };
                self.remote_git_run(remote_shell(&command), cx);
            }
            return;
        }
        let Some(repo) = self.git.clone() else {
            return;
        };
        let operation = self
            .git_status
            .as_ref()
            .map(|status| status.operation)
            .unwrap_or(GitOperation::None);
        self.run_local_git_task(
            move || {
                match operation {
                    GitOperation::Merge => repo.merge_continue(),
                    GitOperation::Rebase => repo.rebase_continue(),
                    GitOperation::CherryPick => repo.cherry_pick_continue(),
                    GitOperation::Revert => repo.revert_continue(),
                    GitOperation::None => repo.merge_continue(),
                }
                .map(|_| ())
                .map_err(|error| error.to_string())
            },
            |this, result, cx| match result {
                Ok(()) => {
                    this.git_error = None;
                    this.refresh_git(cx);
                }
                Err(error) => this.git_error = Some(error),
            },
            cx,
        );
    }

    pub(super) fn resolve_git_conflict(
        &mut self,
        path: String,
        side: Option<ConflictSide>,
        cx: &mut Context<Self>,
    ) {
        if let Some(remote) = self.remote_git.clone() {
            let command = (|| -> Result<String, cob_gitcmd::GitCommandError> {
                let add = cob_gitcmd::add_path(&remote.root, &path, PathPlatform::Posix)?;
                let side = match side {
                    Some(ConflictSide::Ours) => Some("ours"),
                    Some(ConflictSide::Theirs) => Some("theirs"),
                    None => None,
                };
                match side {
                    Some(side) => {
                        let checkout = cob_gitcmd::checkout_side(
                            &remote.root,
                            side,
                            &path,
                            PathPlatform::Posix,
                        )?;
                        Ok(cob_gitcmd::shell_and(&[checkout, add], shq))
                    }
                    None => Ok(remote_shell(&add)),
                }
            })();
            match command {
                Ok(command) => self.remote_git_run(command, cx),
                Err(error) => {
                    self.git_error = Some(error.to_string());
                    cx.notify();
                }
            }
            return;
        }
        let Some(repo) = self.git.clone() else {
            return;
        };
        let task_path = path.clone();
        self.run_local_git_task(
            move || {
                match side {
                    Some(side) => repo.resolve_conflict(&task_path, side),
                    None => repo.mark_resolved(&task_path),
                }
                .map_err(|error| error.to_string())
            },
            move |this, result, cx| match result {
                Ok(()) => {
                    this.git_error = None;
                    this.reload_open_diff(&path, cx);
                    this.refresh_git(cx);
                }
                Err(error) => this.git_error = Some(error),
            },
            cx,
        );
    }

    pub(super) fn start_new_branch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let input = cx.new(|cx| TextField::new("", "new branch name", false, cx));
        let focus = input.read(cx).focus_handle().clone();
        window.focus(&focus, cx);
        self.branch_input = Some(input);
        self.branch_error = None;
        cx.notify();
    }

    pub(super) fn commit_new_branch(&mut self, cx: &mut Context<Self>) {
        let Some(input) = self.branch_input.clone() else {
            return;
        };
        let name = input.read(cx).value().trim().to_string();
        if name.is_empty() {
            self.branch_error = Some(
                self.tr("Enter a branch name.", "请输入分支名。")
                    .to_string(),
            );
            cx.notify();
            return;
        }
        if let Some(remote) = self.remote_git.clone() {
            self.branch_input = None;
            self.run_remote_git(cob_gitcmd::switch_create(&remote.root, &name), cx);
            return;
        }
        let Some(repo) = self.git.clone() else {
            return;
        };
        self.run_local_git_task(
            move || repo.create_branch(&name).map_err(|error| error.to_string()),
            |this, result, cx| match result {
                Ok(()) => {
                    this.branch_input = None;
                    this.branch_error = None;
                    this.git_error = None;
                    this.refresh_git(cx);
                }
                Err(error) => this.branch_error = Some(error),
            },
            cx,
        );
    }

    pub(super) fn delete_git_branch(&mut self, name: String, cx: &mut Context<Self>) {
        if let Some(remote) = self.remote_git.clone() {
            self.run_remote_git(cob_gitcmd::branch_delete(&remote.root, &name), cx);
            return;
        }
        let Some(repo) = self.git.clone() else {
            return;
        };
        self.run_local_git_task(
            move || {
                repo.delete_branch(&name, false)
                    .map_err(|error| error.to_string())
            },
            |this, result, cx| match result {
                Ok(()) => {
                    this.git_error = None;
                    this.refresh_git(cx);
                }
                Err(error) => this.git_error = Some(error),
            },
            cx,
        );
    }

    pub(super) fn stash_changes(&mut self, cx: &mut Context<Self>) {
        if self.remote_git.is_some() {
            self.git_error = Some(
                self.tr(
                    "Stash is not available in SSH windows yet.",
                    "SSH 窗口暂不支持储藏。",
                )
                .to_string(),
            );
            cx.notify();
            return;
        }
        let Some(repo) = self.git.clone() else {
            return;
        };
        self.run_local_git_task(
            move || {
                repo.stash("CobDeck stash", true)
                    .map(|_| ())
                    .map_err(|error| error.to_string())
            },
            |this, result, cx| match result {
                Ok(()) => {
                    this.git_error = None;
                    this.git_stashes_open = true;
                    this.refresh_git(cx);
                }
                Err(error) => this.git_error = Some(error),
            },
            cx,
        );
    }

    pub(super) fn apply_stash(&mut self, commit: String, pop: bool, cx: &mut Context<Self>) {
        if self.remote_git.is_some() {
            self.git_error = Some(
                self.tr(
                    "Stash is not available in SSH windows yet.",
                    "SSH 窗口暂不支持储藏。",
                )
                .to_string(),
            );
            cx.notify();
            return;
        }
        let Some(repo) = self.git.clone() else {
            return;
        };
        self.run_local_git_task(
            move || {
                repo.stash_apply(&commit, pop)
                    .map(|_| ())
                    .map_err(|error| error.to_string())
            },
            |this, result, cx| match result {
                Ok(()) => {
                    this.git_error = None;
                    this.refresh_git(cx);
                }
                Err(error) => this.git_error = Some(error),
            },
            cx,
        );
    }

    pub(super) fn drop_stash(&mut self, commit: String, cx: &mut Context<Self>) {
        if self.remote_git.is_some() {
            self.git_error = Some(
                self.tr(
                    "Stash is not available in SSH windows yet.",
                    "SSH 窗口暂不支持储藏。",
                )
                .to_string(),
            );
            cx.notify();
            return;
        }
        let Some(repo) = self.git.clone() else {
            return;
        };
        self.run_local_git_task(
            move || repo.stash_drop(&commit).map_err(|error| error.to_string()),
            |this, result, cx| match result {
                Ok(()) => {
                    this.git_error = None;
                    this.refresh_git(cx);
                }
                Err(error) => this.git_error = Some(error),
            },
            cx,
        );
    }

    pub(super) fn git_remote(&mut self, action: GitRemote, cx: &mut Context<Self>) {
        if let Some(remote) = self.remote_git.clone() {
            let command = match action {
                GitRemote::Fetch => cob_gitcmd::fetch(&remote.root),
                GitRemote::Pull => cob_gitcmd::pull(&remote.root),
                GitRemote::Push => cob_gitcmd::push(&remote.root),
            };
            self.remote_git_run(remote_shell(&command), cx);
            return;
        }
        let Some(repo) = self.git.clone() else {
            return;
        };
        self.run_local_git_task(
            move || {
                match action {
                    GitRemote::Fetch => repo.fetch(),
                    GitRemote::Pull => repo.pull(),
                    GitRemote::Push => repo.push(),
                }
                .map(|output| {
                    let first = output.lines().next().unwrap_or("").trim();
                    (!first.is_empty()).then(|| first.to_string())
                })
                .map_err(|error| error.to_string())
            },
            |this, result, cx| {
                this.git_error = match result {
                    Ok(message) => message,
                    Err(error) => Some(error),
                };
                this.refresh_git(cx);
            },
            cx,
        );
    }

    /// Run a command built and validated by `cob-gitcmd`, surfacing a refused
    /// path or branch in the SCM panel instead of sending it to the shell.
    fn run_remote_git(
        &mut self,
        command: Result<GitCommand, cob_gitcmd::GitCommandError>,
        cx: &mut Context<Self>,
    ) {
        match command {
            Ok(command) => self.remote_git_run(remote_shell(&command), cx),
            Err(error) => {
                self.git_error = Some(error.to_string());
                cx.notify();
            }
        }
    }

    /// Run a remote Git mutation and reload the diff tabs of the paths it
    /// touched, matching the local branch of the same action. Without this a
    /// staged/discarded diff keeps showing the pre-command content.
    fn run_remote_git_paths(
        &mut self,
        command: Result<GitCommand, cob_gitcmd::GitCommandError>,
        paths: Vec<String>,
        cx: &mut Context<Self>,
    ) {
        match command {
            Ok(command) => self.run_remote_git_paths_raw(remote_shell(&command), paths, cx),
            Err(error) => {
                self.git_error = Some(error.to_string());
                cx.notify();
            }
        }
    }

    fn run_remote_git_paths_raw(
        &mut self,
        command: String,
        paths: Vec<String>,
        cx: &mut Context<Self>,
    ) {
        self.remote_git_run_with(command, cx, move |this, cx| {
            for path in &paths {
                this.reload_open_diff(path, cx);
            }
        });
    }

    pub(super) fn remote_git_run(&mut self, command: String, cx: &mut Context<Self>) {
        self.remote_git_run_with(command, cx, |_, _| {});
    }

    /// Run a remote git command and, only when it succeeds, apply a follow-up
    /// action (clearing the commit message, pushing after a commit).
    pub(super) fn remote_git_run_with(
        &mut self,
        command: String,
        cx: &mut Context<Self>,
        on_success: impl FnOnce(&mut Self, &mut Context<Self>) + 'static,
    ) {
        let Some(remote) = self.remote_git.clone() else {
            return;
        };
        let generation = self.remote_git_generation;
        let (tx, rx) = async_channel::bounded(1);
        runtime::runtime().spawn(async move {
            let result = remote
                .control
                .exec(&command, Duration::from_secs(20), 1024 * 1024)
                .await;
            let _ = tx.send(result).await;
        });
        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.recv().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                if this.remote_git_generation != generation {
                    return;
                }
                match result {
                    Ok(output) => {
                        let failed = output.rejected
                            || output.timed_out
                            || output.exit_status.is_some_and(|status| status != 0);
                        if failed {
                            let error = output.stderr_text();
                            this.git_error = Some(if error.is_empty() {
                                "remote git command failed".to_string()
                            } else {
                                error
                            });
                        } else {
                            this.git_error = None;
                            on_success(this, cx);
                        }
                    }
                    Err(error) => this.git_error = Some(format!("{error:#}")),
                }
                this.refresh_remote_git(cx);
            });
        })
        .detach();
    }
}

/// Expand a selection with the source path of every rename it contains.
/// Staging or unstaging only the new path leaves the old index entry behind.
fn with_rename_sources(status: &GitStatus, paths: &[String]) -> Vec<String> {
    let mut expanded: Vec<String> = Vec::with_capacity(paths.len());
    for path in paths {
        if !expanded.iter().any(|existing| existing == path) {
            expanded.push(path.clone());
        }
        if let Some(orig) = status
            .files
            .iter()
            .find(|file| &file.path == path)
            .and_then(|file| file.orig_path.as_ref())
        {
            if !expanded.iter().any(|existing| existing == orig) {
                expanded.push(orig.clone());
            }
        }
    }
    expanded
}

/// Render a shared Git command for the remote POSIX shell.
fn remote_shell(command: &GitCommand) -> String {
    command.shell(shq)
}

/// Build the remote "discard the staged side too" command.
///
/// The reset must succeed before the destructive clean may run: if it fails,
/// the index state is unknown and cleaning the working tree could delete a
/// file the user did not ask to discard. After a successful reset a newly
/// added file is untracked, so `restore` fails and `clean` removes it; for a
/// tracked file `restore` succeeds and `clean` is never needed.
/// Restore every selected path, falling back to `clean -f` for paths that are
/// untracked (the new side of a rename, or a file that a reset just unstaged).
/// A tracked path restores; `clean` is a no-op for it. The caller puts
/// `unstage_paths` in front with `&&`, so a failed reset aborts the discard.
fn remote_discard_command(
    root: &str,
    paths: &[String],
) -> Result<String, cob_gitcmd::GitCommandError> {
    let mut groups = Vec::with_capacity(paths.len());
    for path in paths {
        let restore = cob_gitcmd::restore_worktree(root, path, PathPlatform::Posix)?;
        let clean = cob_gitcmd::clean(root, path, PathPlatform::Posix)?;
        groups.push(format!(
            "({} || {})",
            remote_shell(&restore),
            remote_shell(&clean)
        ));
    }
    Ok(groups.join(" && "))
}

/// Apply the same smart-commit sequence as the remote backend. A push failure
/// is returned separately because the commit already succeeded and its message
/// must still be cleared.
enum LocalCommitOutcome {
    Committed { push_error: Option<String> },
    NoStagedChanges,
    Nothing,
}

fn run_local_commit(
    repo: &GitRepo,
    scm_options: ScmOptions,
    smart_commit: bool,
    tracked_only: bool,
    options: CommitOptions,
    message: &str,
    post: PostCommitCommand,
) -> Result<LocalCommitOutcome, String> {
    let status = repo.status().map_err(|error| error.to_string())?;
    let snapshot = ScmSnapshot::from_status(&status, &scm_options);
    let (plan, paths) =
        smart_commit_decision_from_status(&snapshot, &status, smart_commit, tracked_only);
    match plan {
        SmartCommitPlan::StageAll => repo.stage_all().map_err(|error| error.to_string())?,
        SmartCommitPlan::StageTracked if !paths.is_empty() => {
            repo.stage(&paths).map_err(|error| error.to_string())?
        }
        SmartCommitPlan::StageTracked | SmartCommitPlan::CommitIndex => {}
        SmartCommitPlan::NoStagedChanges => return Ok(LocalCommitOutcome::NoStagedChanges),
        SmartCommitPlan::Nothing => return Ok(LocalCommitOutcome::Nothing),
    }
    repo.commit_with(message, options)
        .map_err(|error| error.to_string())?;
    if matches!(post, PostCommitCommand::Push | PostCommitCommand::Sync)
        && let Err(error) = repo.push()
    {
        return Ok(LocalCommitOutcome::Committed {
            push_error: Some(error.to_string()),
        });
    }
    Ok(LocalCommitOutcome::Committed { push_error: None })
}

/// Build the remote commit command line.
///
/// Remote and local commits must agree: staging uses `add -A` (so a deletion
/// survives) and `StageTracked` stages exactly the filtered paths instead of a
/// blanket `git add -u`, which would also mark unresolved conflicts resolved.
fn remote_commit_command(
    root: &str,
    plan: SmartCommitPlan,
    paths: &[String],
    options: &cob_git::CommitOptions,
    message: &str,
) -> Result<String, cob_gitcmd::GitCommandError> {
    let mut commands: Vec<GitCommand> = Vec::new();
    match plan {
        SmartCommitPlan::StageAll => commands.push(cob_gitcmd::stage_all(root)),
        SmartCommitPlan::StageTracked if !paths.is_empty() => {
            commands.push(cob_gitcmd::stage_paths(root, paths, PathPlatform::Posix)?);
        }
        _ => {}
    }
    let flags = cob_gitcmd::CommitFlags {
        amend: options.amend,
        all: options.all,
        sign_off: options.sign_off,
        no_verify: options.no_verify,
        allow_empty: options.allow_empty,
    };
    commands.push(flags.message(root, message));
    Ok(cob_gitcmd::shell_and(&commands, shq))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options() -> cob_git::CommitOptions {
        cob_git::CommitOptions::default()
    }

    fn temp_scm_repo(name: &str) -> Option<(PathBuf, GitRepo)> {
        let dir = std::env::temp_dir().join(format!("cobdeck-scm-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).ok()?;
        let run = |args: &[&str]| {
            std::process::Command::new("git")
                .arg("-C")
                .arg(&dir)
                .args(args)
                .output()
                .ok()
                .filter(|output| output.status.success())
        };
        run(&["init"]).or_else(|| run(&["init", "-b", "main"]))?;
        run(&["config", "user.name", "CobDeck Test"])?;
        run(&["config", "user.email", "test@example.com"])?;
        let repo = GitRepo::new(&dir).ok()?;
        Some((dir, repo))
    }

    #[test]
    fn local_git_worker_submits_without_waiting_and_runs_in_order() {
        let worker = LocalGitWorker::new();
        let (started_tx, started_rx) = async_channel::bounded(1);
        let (release_tx, release_rx) = async_channel::bounded(1);
        assert!(worker.submit(move || {
            started_tx.send_blocking(()).unwrap();
            release_rx.recv_blocking().unwrap();
        }));
        started_rx.recv_blocking().unwrap();

        let (second_tx, second_rx) = async_channel::bounded(1);
        assert!(worker.submit(move || {
            second_tx.send_blocking(()).unwrap();
        }));
        assert!(
            second_rx.try_recv().is_err(),
            "the second task ran while the first was still active"
        );

        release_tx.send_blocking(()).unwrap();
        second_rx.recv_blocking().unwrap();
    }

    #[test]
    fn local_git_worker_survives_a_panicking_task() {
        let worker = LocalGitWorker::new();
        assert!(worker.submit(|| panic!("expected test panic")));
        let (done_tx, done_rx) = async_channel::bounded(1);
        assert!(worker.submit(move || {
            done_tx.send_blocking(()).unwrap();
        }));
        done_rx.recv_blocking().unwrap();
    }

    #[test]
    fn local_smart_commit_reads_fresh_status_off_the_ui_thread() {
        let Some((dir, repo)) = temp_scm_repo("async-commit") else {
            return;
        };
        std::fs::write(dir.join("new.txt"), "committed from the worker\n").unwrap();

        let outcome = run_local_commit(
            &repo,
            ScmOptions::default(),
            true,
            false,
            options(),
            "async commit",
            PostCommitCommand::None,
        )
        .unwrap();
        assert!(matches!(
            outcome,
            LocalCommitOutcome::Committed { push_error: None }
        ));
        assert!(repo.status().unwrap().files.is_empty());
        assert_eq!(repo.log(1).unwrap()[0].subject, "async commit");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn staging_a_rename_includes_the_old_path() {
        let status = GitStatus {
            is_repo: true,
            root: std::path::PathBuf::new(),
            branch: "main".into(),
            upstream: None,
            ahead: 0,
            behind: 0,
            operation: GitOperation::None,
            files: vec![GitFile {
                path: "new.txt".into(),
                orig_path: Some("old.txt".into()),
                index: 'R',
                worktree: '.',
                staged: true,
                unstaged: false,
                kind: "renamed".into(),
                label: "R".into(),
            }],
            ignored: Vec::new(),
            error: None,
        };
        assert_eq!(
            with_rename_sources(&status, &["new.txt".to_string()]),
            vec!["new.txt".to_string(), "old.txt".to_string()]
        );
    }

    #[test]
    fn a_failed_remote_reset_never_reaches_the_destructive_clean() {
        let paths = vec!["new.txt".to_string(), "old.txt".to_string()];
        let reset = cob_gitcmd::unstage_paths("/srv/app", &paths, PathPlatform::Posix).unwrap();
        let discard = remote_discard_command("/srv/app", &paths).unwrap();
        let staged = format!("{} && {}", remote_shell(&reset), discard);
        assert!(
            staged.starts_with("git -C '/srv/app' reset -- 'new.txt' 'old.txt' && "),
            "{staged}"
        );
        // Each path is restored, with clean only as the `||` fallback.
        assert_eq!(discard.matches(" || ").count(), 2, "{discard}");
        assert!(
            !discard.contains(") || git -C '/srv/app' reset"),
            "{discard}"
        );
        assert!(
            discard.contains("restore --worktree -- 'old.txt'"),
            "{discard}"
        );
    }

    #[test]
    fn a_tracked_smart_commit_stages_only_the_filtered_paths() {
        let command = remote_commit_command(
            "/srv/app",
            SmartCommitPlan::StageTracked,
            &["src/a.rs".to_string(), "old name.rs".to_string()],
            &options(),
            "msg",
        )
        .unwrap();
        assert!(
            command.starts_with("git -C '/srv/app' add -A -- 'src/a.rs' 'old name.rs' && "),
            "{command}"
        );
        assert!(!command.contains("add -u"), "{command}");
    }

    #[test]
    fn a_stage_all_smart_commit_stages_deletions_too() {
        let command = remote_commit_command(
            "/srv/app",
            SmartCommitPlan::StageAll,
            &[],
            &options(),
            "msg",
        )
        .unwrap();
        assert_eq!(
            command,
            "git -C '/srv/app' add -A && git -C '/srv/app' commit -m 'msg'"
        );
    }

    #[test]
    fn commit_flags_and_quoting() {
        let mut flags = options();
        flags.amend = true;
        flags.sign_off = true;
        let command = remote_commit_command(
            "/srv/app",
            SmartCommitPlan::CommitIndex,
            &[],
            &flags,
            "it's done",
        )
        .unwrap();
        // `shq` escapes a quote as `'\''` so the shell still sees one argument.
        assert_eq!(
            command,
            "git -C '/srv/app' commit --amend --signoff -m 'it'\\''s done'"
        );

        // An empty message means "amend without editing the message".
        let command = remote_commit_command(
            "/srv/app",
            SmartCommitPlan::CommitIndex,
            &[],
            &options(),
            "",
        )
        .unwrap();
        assert!(command.ends_with(" commit --no-edit"), "{command}");
    }

    #[test]
    fn branch_log_and_stash_are_only_fetched_for_the_visible_git_panel() {
        // A pane/tab switch should not pay for three extra `git` processes
        // while a hidden or non-Git dock cannot paint their data.
        assert!(git_panel_visible(true, DockTab::Git));
        assert!(!git_panel_visible(false, DockTab::Git));
        assert!(!git_panel_visible(true, DockTab::Files));
        assert!(!git_panel_visible(true, DockTab::Search));
    }
}
