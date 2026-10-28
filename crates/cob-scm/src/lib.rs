//! Source-control view model.
//!
//! The UI consumes [`ScmSnapshot`]s and never calls Git directly. `cob-git`
//! produces a [`GitStatus`]; [`ScmSnapshot::from_status`] groups its files the
//! way VS Code's SCM view does: merge, staged, changes and untracked.
//!
//! The model deliberately stays UI- and platform-free. It does not touch the
//! filesystem, spawn Git, or depend on GPUI, so grouping and selection rules can
//! be tested without a window.

use std::collections::{BTreeSet, HashSet};
use std::path::PathBuf;

use cob_git::{GitFile, GitOperation, GitStatus};

/// The four resource groups shown by the Source Control view, in display order.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "camelCase")]
pub enum ScmSectionKind {
    Merge,
    Staged,
    Changes,
    Untracked,
}

impl ScmSectionKind {
    pub const ALL: [Self; 4] = [Self::Merge, Self::Staged, Self::Changes, Self::Untracked];

    /// Stable id used by persisted collapse state and logs.
    pub fn id(self) -> &'static str {
        match self {
            Self::Merge => "merge",
            Self::Staged => "index",
            Self::Changes => "workingTree",
            Self::Untracked => "untracked",
        }
    }

    /// English label, matching VS Code's default labels. The UI localizes this
    /// through its own translation table.
    pub fn label(self) -> &'static str {
        match self {
            Self::Merge => "Merge Changes",
            Self::Staged => "Staged Changes",
            Self::Changes => "Changes",
            Self::Untracked => "Untracked Changes",
        }
    }

    /// Whether the section is hidden when it has no resources. The staged
    /// section can be forced visible by `always_show_staged`.
    pub fn hide_when_empty(self) -> bool {
        !matches!(self, Self::Changes)
    }
}

/// Where Git places untracked (and ignored) files.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum UntrackedMode {
    /// Put untracked files in the Changes section (VS Code's default).
    #[default]
    Mixed,
    /// Give untracked files their own section.
    Separate,
    /// Do not show untracked files at all.
    Hidden,
}

impl UntrackedMode {
    pub fn from_id(value: &str) -> Option<Self> {
        match value {
            "mixed" => Some(Self::Mixed),
            "separate" => Some(Self::Separate),
            "hidden" => Some(Self::Hidden),
            _ => None,
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            Self::Mixed => "mixed",
            Self::Separate => "separate",
            Self::Hidden => "hidden",
        }
    }
}

/// What a single click on a resource should open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpenMode {
    File,
    Diff,
}

/// One changed path in one section. The same path may appear in both the staged
/// and changes sections when it has index and worktree modifications.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScmResource {
    pub path: String,
    pub orig_path: Option<String>,
    /// Single-letter status: M/A/D/R/C/T/U/I/! (conflict).
    pub code: char,
    pub section: ScmSectionKind,
    pub open_mode: OpenMode,
}

/// A selection is scoped to a section: the same path can be selected once in
/// Staged and once in Changes, and each is acted on independently.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ScmSelection {
    pub section: ScmSectionKind,
    pub path: String,
}

#[derive(Clone, Debug)]
pub struct ScmSection {
    pub kind: ScmSectionKind,
    pub resources: Vec<ScmResource>,
    pub hide_when_empty: bool,
}

impl ScmSection {
    fn new(kind: ScmSectionKind, resources: Vec<ScmResource>) -> Self {
        Self {
            kind,
            resources,
            hide_when_empty: kind.hide_when_empty(),
        }
    }

    pub fn count(&self) -> usize {
        self.resources.len()
    }

    pub fn is_empty(&self) -> bool {
        self.resources.is_empty()
    }
}

/// The action shown on the repository row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScmAction {
    Commit,
    Publish,
    Sync,
    Continue,
    None,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScmActionButton {
    pub action: ScmAction,
    pub enabled: bool,
}

/// Settings that affect grouping and open behavior. These mirror the small set
/// of VS Code Git settings CobDeck actually supports.
#[derive(Clone, Copy, Debug)]
pub struct ScmOptions {
    pub untracked: UntrackedMode,
    pub open_diff_on_click: bool,
    pub always_show_staged: bool,
}

impl Default for ScmOptions {
    fn default() -> Self {
        Self {
            untracked: UntrackedMode::Mixed,
            open_diff_on_click: true,
            always_show_staged: false,
        }
    }
}

/// Severity of the commit-message hint shown under the input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ValidationSeverity {
    Info,
    Warning,
    Error,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommitValidation {
    pub severity: ValidationSeverity,
    pub message: String,
}

/// Validate a commit message against the configured total and subject limits.
/// An empty message is always an error; length violations are warnings so the
/// user can still commit a long subject (VS Code never blocks a commit on
/// message length, and neither should CobDeck).
pub fn validate_commit_message(
    message: &str,
    max_total: usize,
    max_subject: usize,
) -> Option<CommitValidation> {
    let trimmed = message.trim();
    if trimmed.is_empty() {
        return Some(CommitValidation {
            severity: ValidationSeverity::Error,
            message: "Commit message is required.".to_string(),
        });
    }
    let subject = trimmed.lines().next().unwrap_or("");
    if subject.chars().count() > max_subject {
        return Some(CommitValidation {
            severity: ValidationSeverity::Warning,
            message: format!(
                "The subject is {} characters; the recommended limit is {max_subject}.",
                subject.chars().count()
            ),
        });
    }
    if trimmed.chars().count() > max_total {
        return Some(CommitValidation {
            severity: ValidationSeverity::Warning,
            message: format!(
                "The message is {} characters; the recommended limit is {max_total}.",
                trimmed.chars().count()
            ),
        });
    }
    None
}

/// Which changes a commit should include when the index is empty.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SmartCommitPlan {
    /// The index already has staged resources.
    CommitIndex,
    /// Stage everything (`git commit --all`).
    StageAll,
    /// Stage tracked changes only (`git commit --all` then untracked stay out,
    /// which the caller implements by staging tracked paths).
    StageTracked,
    /// There is nothing to commit.
    Nothing,
    /// There are changes but smart commit is disabled and nothing is staged.
    NoStagedChanges,
}

/// Decide what smart commit should do. Mirrors the conditions in VS Code's
/// `smartCommit` before it calls `git commit`.
pub fn smart_commit_plan(
    staged: usize,
    changes: usize,
    untracked: usize,
    enabled: bool,
    tracked_only: bool,
) -> SmartCommitPlan {
    if staged > 0 {
        return SmartCommitPlan::CommitIndex;
    }
    if changes == 0 && untracked == 0 {
        return SmartCommitPlan::Nothing;
    }
    if !enabled {
        return SmartCommitPlan::NoStagedChanges;
    }
    if tracked_only {
        if changes > 0 {
            SmartCommitPlan::StageTracked
        } else {
            SmartCommitPlan::Nothing
        }
    } else {
        SmartCommitPlan::StageAll
    }
}

/// An immutable view of one repository at one point in time.
#[derive(Clone, Debug)]
pub struct ScmSnapshot {
    pub root: PathBuf,
    pub branch: String,
    pub upstream: Option<String>,
    pub ahead: u32,
    pub behind: u32,
    pub operation: GitOperation,
    /// Always contains all four sections, in display order.
    pub sections: Vec<ScmSection>,
    pub action_button: ScmActionButton,
    pub error: Option<String>,
}

impl ScmSnapshot {
    pub fn from_status(status: &GitStatus, options: &ScmOptions) -> Self {
        let open_mode = if options.open_diff_on_click {
            OpenMode::Diff
        } else {
            OpenMode::File
        };

        let mut merge = Vec::new();
        let mut staged = Vec::new();
        let mut changes = Vec::new();
        let mut untracked = Vec::new();

        for file in &status.files {
            if file.kind == "conflict" || (file.index == 'U' && file.worktree == 'U') {
                merge.push(resource(file, ScmSectionKind::Merge, '!', OpenMode::Diff));
                continue;
            }

            if file.kind == "untracked" || file.index == '?' {
                match options.untracked {
                    UntrackedMode::Hidden => {}
                    UntrackedMode::Mixed => {
                        changes.push(resource(file, ScmSectionKind::Changes, 'U', OpenMode::File))
                    }
                    UntrackedMode::Separate => untracked.push(resource(
                        file,
                        ScmSectionKind::Untracked,
                        'U',
                        OpenMode::File,
                    )),
                }
                continue;
            }

            if file.staged {
                let code = status_code(file.index, &file.label);
                staged.push(resource(file, ScmSectionKind::Staged, code, open_mode));
            }
            if file.unstaged {
                let code = status_code(file.worktree, &file.label);
                changes.push(resource(file, ScmSectionKind::Changes, code, open_mode));
            }
        }

        for resources in [&mut merge, &mut staged, &mut changes, &mut untracked] {
            resources.sort_by(|a, b| a.path.cmp(&b.path));
        }

        let sections = vec![
            ScmSection::new(ScmSectionKind::Merge, merge),
            ScmSection::new(ScmSectionKind::Staged, staged),
            ScmSection::new(ScmSectionKind::Changes, changes),
            ScmSection::new(ScmSectionKind::Untracked, untracked),
        ];

        let total: usize = sections.iter().map(ScmSection::count).sum();
        let has_conflicts = sections[0].count() > 0;
        let detached = status.branch.is_empty() || status.branch == "detached";
        // Action Button priority, matching `actionButton.ts`: a merge/rebase in
        // progress wins, then commit, then publish, then sync, then a disabled
        // commit button for a clean branch with an upstream.
        let action_button = if has_conflicts || status.operation.is_active() {
            ScmActionButton {
                action: ScmAction::Continue,
                enabled: !has_conflicts,
            }
        } else if total > 0 {
            ScmActionButton {
                action: ScmAction::Commit,
                enabled: true,
            }
        } else if !detached && status.upstream.is_none() {
            ScmActionButton {
                action: ScmAction::Publish,
                enabled: true,
            }
        } else if status.ahead > 0 || status.behind > 0 {
            ScmActionButton {
                action: ScmAction::Sync,
                enabled: true,
            }
        } else {
            ScmActionButton {
                action: ScmAction::Commit,
                enabled: false,
            }
        };

        Self {
            root: status.root.clone(),
            branch: status.branch.clone(),
            upstream: status.upstream.clone(),
            ahead: status.ahead,
            behind: status.behind,
            operation: status.operation,
            sections,
            action_button,
            error: status.error.clone(),
        }
    }

    pub fn total(&self) -> usize {
        self.sections.iter().map(ScmSection::count).sum()
    }

    pub fn is_clean(&self) -> bool {
        self.total() == 0
    }

    pub fn section(&self, kind: ScmSectionKind) -> Option<&ScmSection> {
        self.sections.iter().find(|section| section.kind == kind)
    }

    /// Sections the view should render. Empty sections are omitted; an empty
    /// Staged section is kept only when the user asks for it.
    pub fn visible_sections(&self, options: &ScmOptions) -> Vec<&ScmSection> {
        if self.total() == 0 {
            return if options.always_show_staged {
                self.sections
                    .iter()
                    .filter(|section| section.kind == ScmSectionKind::Staged)
                    .collect()
            } else {
                Vec::new()
            };
        }

        self.sections
            .iter()
            .filter(|section| {
                !section.is_empty()
                    || (options.always_show_staged && section.kind == ScmSectionKind::Staged)
            })
            .collect()
    }

    pub fn resources(&self) -> impl Iterator<Item = &ScmResource> {
        self.sections.iter().flat_map(|section| &section.resources)
    }
}

/// Mutable UI state layered over a snapshot. Selection and collapse state
/// survive refreshes as long as the resources still exist.
#[derive(Clone, Debug, Default)]
pub struct ScmViewState {
    pub snapshot: Option<ScmSnapshot>,
    pub selection: BTreeSet<ScmSelection>,
    /// The resource a shift-click range starts from.
    pub anchor: Option<ScmSelection>,
    pub collapsed: HashSet<ScmSectionKind>,
    pub filter: String,
}

impl ScmViewState {
    pub fn set_snapshot(&mut self, snapshot: ScmSnapshot) {
        let available: HashSet<ScmSelection> = snapshot
            .resources()
            .map(|resource| ScmSelection {
                section: resource.section,
                path: resource.path.clone(),
            })
            .collect();
        self.selection.retain(|item| available.contains(item));
        if self
            .anchor
            .as_ref()
            .is_some_and(|anchor| !available.contains(anchor))
        {
            self.anchor = None;
        }
        self.snapshot = Some(snapshot);
    }

    pub fn clear_selection(&mut self) {
        self.selection.clear();
        self.anchor = None;
    }

    pub fn is_selected(&self, section: ScmSectionKind, path: &str) -> bool {
        self.selection
            .iter()
            .any(|item| item.section == section && item.path == path)
    }

    pub fn selected_count(&self) -> usize {
        self.selection.len()
    }

    pub fn anchor_path(&self, section: ScmSectionKind) -> Option<String> {
        self.anchor
            .as_ref()
            .filter(|anchor| anchor.section == section)
            .map(|anchor| anchor.path.clone())
    }

    /// Replace the selection with one resource.
    pub fn select_only(&mut self, section: ScmSectionKind, path: &str) {
        let item = ScmSelection {
            section,
            path: path.to_string(),
        };
        self.selection.clear();
        self.selection.insert(item.clone());
        self.anchor = Some(item);
    }

    /// Ctrl/Cmd-click: add or remove one resource.
    pub fn toggle_selection(&mut self, section: ScmSectionKind, path: &str) {
        let item = ScmSelection {
            section,
            path: path.to_string(),
        };
        if !self.selection.remove(&item) {
            self.selection.insert(item.clone());
        }
        self.anchor = Some(item);
    }

    /// Shift-click within one section. `ordered` must be the section's visible
    /// resource order; a missing anchor falls back to selecting the target.
    pub fn select_range(
        &mut self,
        section: ScmSectionKind,
        ordered: &[String],
        anchor: &str,
        target: &str,
    ) {
        let start = ordered.iter().position(|path| path == anchor);
        let end = ordered.iter().position(|path| path == target);
        let (Some(start), Some(end)) = (start, end) else {
            self.select_only(section, target);
            return;
        };

        let (lo, hi) = if start <= end {
            (start, end)
        } else {
            (end, start)
        };
        self.selection.retain(|item| item.section != section);
        for path in &ordered[lo..=hi] {
            self.selection.insert(ScmSelection {
                section,
                path: path.clone(),
            });
        }
        self.anchor = Some(ScmSelection {
            section,
            path: target.to_string(),
        });
    }

    pub fn toggle_section(&mut self, section: ScmSectionKind) {
        if !self.collapsed.remove(&section) {
            self.collapsed.insert(section);
        }
    }

    pub fn is_collapsed(&self, section: ScmSectionKind) -> bool {
        self.collapsed.contains(&section)
    }

    /// Paths selected in one section, in stable order. Operations use these
    /// rather than raw selection entries.
    pub fn paths_in(&self, section: ScmSectionKind) -> Vec<String> {
        self.selection
            .iter()
            .filter(|item| item.section == section)
            .map(|item| item.path.clone())
            .collect()
    }
}

fn resource(
    file: &GitFile,
    section: ScmSectionKind,
    code: char,
    open_mode: OpenMode,
) -> ScmResource {
    ScmResource {
        path: file.path.clone(),
        orig_path: file.orig_path.clone(),
        code,
        section,
        open_mode,
    }
}

fn status_code(value: char, fallback: &str) -> char {
    match value {
        'M' | 'A' | 'D' | 'R' | 'C' | 'T' | 'U' => value,
        '?' => 'U',
        '!' => 'I',
        '.' | ' ' => fallback.chars().next().unwrap_or('M'),
        _ => fallback.chars().next().unwrap_or('M'),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(
        index: char,
        worktree: char,
        staged: bool,
        unstaged: bool,
        kind: &str,
        label: &str,
    ) -> GitFile {
        GitFile {
            path: "src/main.rs".to_string(),
            orig_path: None,
            index,
            worktree,
            staged,
            unstaged,
            kind: kind.to_string(),
            label: label.to_string(),
        }
    }

    fn make_status(files: Vec<GitFile>) -> GitStatus {
        GitStatus {
            is_repo: true,
            root: PathBuf::from("/repo"),
            branch: "main".to_string(),
            upstream: Some("origin/main".to_string()),
            ahead: 0,
            behind: 0,
            operation: GitOperation::None,
            files,
            error: None,
        }
    }

    #[test]
    fn splits_staged_and_worktree_changes() {
        let status = make_status(vec![file('M', 'M', true, true, "modified", "M")]);
        let snapshot = ScmSnapshot::from_status(&status, &ScmOptions::default());
        assert_eq!(snapshot.section(ScmSectionKind::Staged).unwrap().count(), 1);
        assert_eq!(
            snapshot.section(ScmSectionKind::Changes).unwrap().count(),
            1
        );
        assert_eq!(snapshot.total(), 2);
        assert_eq!(snapshot.action_button.action, ScmAction::Commit);
        assert!(snapshot.action_button.enabled);
    }

    #[test]
    fn untracked_mode_controls_section() {
        let status = make_status(vec![file('?', '?', false, true, "untracked", "U")]);

        let mixed = ScmSnapshot::from_status(&status, &ScmOptions::default());
        assert_eq!(mixed.section(ScmSectionKind::Changes).unwrap().count(), 1);
        assert_eq!(mixed.section(ScmSectionKind::Untracked).unwrap().count(), 0);

        let separate = ScmSnapshot::from_status(
            &status,
            &ScmOptions {
                untracked: UntrackedMode::Separate,
                ..ScmOptions::default()
            },
        );
        assert_eq!(
            separate.section(ScmSectionKind::Untracked).unwrap().count(),
            1
        );

        let hidden = ScmSnapshot::from_status(
            &status,
            &ScmOptions {
                untracked: UntrackedMode::Hidden,
                ..ScmOptions::default()
            },
        );
        assert_eq!(hidden.total(), 0);
    }

    #[test]
    fn conflicts_go_to_merge_and_offer_continue() {
        let status = make_status(vec![file('U', 'U', true, true, "conflict", "U")]);
        let snapshot = ScmSnapshot::from_status(&status, &ScmOptions::default());
        let merge = snapshot.section(ScmSectionKind::Merge).unwrap();
        assert_eq!(merge.count(), 1);
        assert_eq!(merge.resources[0].code, '!');
        assert_eq!(snapshot.action_button.action, ScmAction::Continue);
        // Continue is disabled until every conflict is marked resolved.
        assert!(!snapshot.action_button.enabled);
    }

    #[test]
    fn clean_repository_disables_commit() {
        let snapshot = ScmSnapshot::from_status(&make_status(Vec::new()), &ScmOptions::default());
        assert!(snapshot.is_clean());
        assert_eq!(snapshot.action_button.action, ScmAction::Commit);
        assert!(!snapshot.action_button.enabled);
        assert!(snapshot.visible_sections(&ScmOptions::default()).is_empty());
    }

    #[test]
    fn ahead_or_behind_offers_sync() {
        let mut status = make_status(Vec::new());
        status.ahead = 2;
        let snapshot = ScmSnapshot::from_status(&status, &ScmOptions::default());
        assert_eq!(snapshot.action_button.action, ScmAction::Sync);
        assert!(snapshot.action_button.enabled);
    }

    #[test]
    fn empty_staged_section_is_optional() {
        let status = make_status(vec![file('M', '.', false, true, "modified", "M")]);
        let snapshot = ScmSnapshot::from_status(&status, &ScmOptions::default());
        assert_eq!(snapshot.visible_sections(&ScmOptions::default()).len(), 1);

        let options = ScmOptions {
            always_show_staged: true,
            ..ScmOptions::default()
        };
        let visible = snapshot.visible_sections(&options);
        assert_eq!(visible.len(), 2);
        assert_eq!(visible[0].kind, ScmSectionKind::Staged);
    }

    #[test]
    fn selection_is_scoped_to_section_and_survives_refresh() {
        let mut state = ScmViewState::default();
        let status = make_status(vec![file('M', 'M', true, true, "modified", "M")]);
        state.set_snapshot(ScmSnapshot::from_status(&status, &ScmOptions::default()));

        state.selection.insert(ScmSelection {
            section: ScmSectionKind::Staged,
            path: "src/main.rs".to_string(),
        });
        state.selection.insert(ScmSelection {
            section: ScmSectionKind::Changes,
            path: "src/main.rs".to_string(),
        });
        assert_eq!(
            state.paths_in(ScmSectionKind::Staged),
            vec!["src/main.rs".to_string()]
        );
        assert_eq!(
            state.paths_in(ScmSectionKind::Changes),
            vec!["src/main.rs".to_string()]
        );

        // A refresh that only keeps the working-tree entry drops the staged one.
        let only_worktree = make_status(vec![file('M', '.', false, true, "modified", "M")]);
        state.set_snapshot(ScmSnapshot::from_status(
            &only_worktree,
            &ScmOptions::default(),
        ));
        assert!(state.paths_in(ScmSectionKind::Staged).is_empty());
        assert_eq!(
            state.paths_in(ScmSectionKind::Changes),
            vec!["src/main.rs".to_string()]
        );
    }

    #[test]
    fn selection_modes_and_range() {
        let mut state = ScmViewState::default();
        state.select_only(ScmSectionKind::Changes, "b");
        assert!(state.is_selected(ScmSectionKind::Changes, "b"));
        assert_eq!(
            state.anchor_path(ScmSectionKind::Changes).as_deref(),
            Some("b")
        );

        state.toggle_selection(ScmSectionKind::Changes, "c");
        assert!(state.is_selected(ScmSectionKind::Changes, "c"));
        state.toggle_selection(ScmSectionKind::Changes, "b");
        assert!(!state.is_selected(ScmSectionKind::Changes, "b"));
        assert_eq!(state.selected_count(), 1);

        let ordered = vec![
            "a".to_string(),
            "b".to_string(),
            "c".to_string(),
            "d".to_string(),
        ];
        state.select_range(ScmSectionKind::Changes, &ordered, "c", "a");
        assert_eq!(
            state.paths_in(ScmSectionKind::Changes),
            vec!["a".to_string(), "b".to_string(), "c".to_string()]
        );
        assert_eq!(
            state.anchor_path(ScmSectionKind::Changes).as_deref(),
            Some("a")
        );
    }

    #[test]
    fn clean_branch_without_upstream_offers_publish() {
        let mut status = make_status(Vec::new());
        status.upstream = None;
        let snapshot = ScmSnapshot::from_status(&status, &ScmOptions::default());
        assert_eq!(snapshot.action_button.action, ScmAction::Publish);
        assert!(snapshot.action_button.enabled);
    }

    #[test]
    fn merge_in_progress_offers_continue_but_disabled_while_conflicted() {
        let mut status = make_status(Vec::new());
        status.operation = GitOperation::Merge;
        let snapshot = ScmSnapshot::from_status(&status, &ScmOptions::default());
        assert_eq!(snapshot.action_button.action, ScmAction::Continue);
        assert!(snapshot.action_button.enabled);

        let mut conflicted = make_status(vec![file('U', 'U', true, true, "conflict", "U")]);
        conflicted.operation = GitOperation::Merge;
        let snapshot = ScmSnapshot::from_status(&conflicted, &ScmOptions::default());
        assert_eq!(snapshot.action_button.action, ScmAction::Continue);
        assert!(!snapshot.action_button.enabled);
    }

    #[test]
    fn commit_message_validation_reports_empty_and_length() {
        assert_eq!(
            validate_commit_message("   ", 72, 50).unwrap().severity,
            ValidationSeverity::Error
        );
        assert!(validate_commit_message("fix: short", 72, 50).is_none());
        let long_subject = "x".repeat(60);
        assert_eq!(
            validate_commit_message(&long_subject, 72, 50)
                .unwrap()
                .severity,
            ValidationSeverity::Warning
        );
        let long_body = format!("subject\n{}", "y".repeat(80));
        assert_eq!(
            validate_commit_message(&long_body, 72, 50)
                .unwrap()
                .severity,
            ValidationSeverity::Warning
        );
    }

    #[test]
    fn smart_commit_plan_matches_index_and_untracked_rules() {
        assert_eq!(
            smart_commit_plan(1, 2, 0, false, false),
            SmartCommitPlan::CommitIndex
        );
        assert_eq!(
            smart_commit_plan(0, 2, 0, true, false),
            SmartCommitPlan::StageAll
        );
        assert_eq!(
            smart_commit_plan(0, 2, 0, true, true),
            SmartCommitPlan::StageTracked
        );
        assert_eq!(
            smart_commit_plan(0, 0, 2, true, true),
            SmartCommitPlan::Nothing
        );
        assert_eq!(
            smart_commit_plan(0, 2, 0, false, false),
            SmartCommitPlan::NoStagedChanges
        );
    }

    #[test]
    fn anchor_is_cleared_when_its_resource_disappears() {
        let mut state = ScmViewState::default();
        let both = make_status(vec![file('M', 'M', true, true, "modified", "M")]);
        state.set_snapshot(ScmSnapshot::from_status(&both, &ScmOptions::default()));
        state.select_only(ScmSectionKind::Staged, "src/main.rs");
        assert!(state.anchor_path(ScmSectionKind::Staged).is_some());

        let only_worktree = make_status(vec![file('M', '.', false, true, "modified", "M")]);
        state.set_snapshot(ScmSnapshot::from_status(
            &only_worktree,
            &ScmOptions::default(),
        ));
        assert_eq!(state.anchor_path(ScmSectionKind::Staged), None);
    }
}
