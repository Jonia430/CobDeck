use super::*;

impl CobDeckApp {
    /// Whether the active tab is a side-by-side diff. Find scans the two diff
    /// sides instead of the (empty, generated) editor buffer.
    pub(in crate::app) fn find_is_diff(&self) -> bool {
        self.active_file().is_some_and(|file| file.diff.is_some())
    }

    /// The match count of whichever target the active tab is.
    pub(in crate::app) fn find_total(&self) -> usize {
        if self.find_is_diff() {
            self.find.diff_matches.len()
        } else {
            self.find.matches.len()
        }
    }

    /// Open the find bar (and optionally its replace row) and focus the query.
    pub(in crate::app) fn open_find(
        &mut self,
        replace: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let is_diff = self.find_is_diff();
        // A diff is read-only: Ctrl+H (replace) has nothing to target, so the
        // bar opens without a replace row instead of carrying dead controls.
        if replace && !is_diff {
            self.find.replace_open = true;
        }
        if !self.find.open {
            self.find.open = true;
            self.find.signature = None;
            self.find.diff_signature = None;
            // Seed the query with the current selection, the way VS Code does.
            // Multi-line selections would make a useless single-line query.
            if !is_diff
                && let Some(file) = self.active_file()
                && let Some(range) = file.selection_range()
                && let Some(selected) = file.text.get(range)
                && !selected.is_empty()
                && !selected.contains('\n')
                && selected.len() <= 200
            {
                let selected = selected.to_string();
                self.find.query.update(cx, |field, cx| {
                    field.set_value(selected, cx);
                    field.select_all(cx);
                });
            }
        }
        // The editor's focus is restored from a pending flag on the next frame;
        // without clearing it the query input would lose focus immediately.
        self.focus_editor_pending = false;
        self.sync_find(cx);
        let input = self.find.query.clone();
        let focus = input.read(cx).focus_handle().clone();
        window.focus(&focus, cx);
        cx.notify();
    }

    pub(in crate::app) fn close_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.find.open = false;
        self.find.matches.clear();
        self.find.diff_matches.clear();
        self.find.diff_lines.clear();
        self.find.error = None;
        self.find.index = None;
        self.find.signature = None;
        self.find.diff_signature = None;
        window.focus(&self.editor_focus, cx);
        self.focus_editor_pending = false;
        cx.notify();
    }

    /// Rescan the buffer when the query, the options or the text changed.
    /// Called from `render`, so it must stay cheap when nothing changed.
    pub(in crate::app) fn sync_find(&mut self, cx: &mut Context<Self>) {
        if !self.find.open {
            return;
        }
        if self.find_is_diff() {
            self.sync_diff_find(cx);
            return;
        }
        // Leaving a diff for a text tab: drop ranges that belong to the other
        // target, or the next diff would paint against them.
        if !self.find.diff_matches.is_empty()
            || !self.find.diff_lines.is_empty()
            || self.find.diff_signature.is_some()
        {
            self.find.diff_matches.clear();
            self.find.diff_lines.clear();
            self.find.diff_signature = None;
            // The index now refers to the diff list; force the editor path to
            // rescan (and re-anchor the index) instead of trusting its cached
            // signature.
            self.find.signature = None;
        }
        let query = self.find.query.read(cx).value().to_string();
        let case_sensitive = self.find.case_sensitive;
        let whole_word = self.find.whole_word;
        let regex = self.find.regex;
        let preserve_case = self.find.preserve_case;
        // Read the signature inputs without holding a borrow across the
        // `replaced` reset below (the buffer itself is cloned after the
        // signature check so an unchanged frame stays cheap).
        let (path, version, len) = match self.active_file() {
            Some(file) => (file.path.clone(), file.version, file.text.len()),
            None => {
                self.find.matches.clear();
                self.find.error = None;
                self.find.index = None;
                self.find.signature = None;
                return;
            }
        };
        let signature = FindSignature {
            path,
            version,
            len,
            query: query.clone(),
            case_sensitive,
            whole_word,
            regex,
            preserve_case,
        };
        if self.find.signature.as_ref() == Some(&signature) {
            return;
        }
        // A new query or a changed document invalidates the Replace All count.
        self.find.replaced = None;
        let options_changed = self.find.signature.as_ref().map_or(true, |previous| {
            previous.query != signature.query
                || previous.case_sensitive != case_sensitive
                || previous.whole_word != whole_word
                || previous.regex != regex
                || previous.preserve_case != preserve_case
                || previous.path != signature.path
        });
        let Some(file) = self.active_file() else {
            return;
        };
        let text = file.text.clone();
        let cursor = file.cursor;
        // An invalid pattern produces no matches; the bar must say so instead
        // of reporting "no results".
        self.find.error = crate::find::query_error(&query, regex, whole_word);
        let matches = crate::find::find_matches(&text, &query, case_sensitive, whole_word, regex);
        self.find.index = if matches.is_empty() {
            None
        } else if options_changed {
            // Start from the caret the way other editors do: the first match at
            // or after it, wrapping to the last one before it.
            matches
                .iter()
                .position(|range| range.start >= cursor)
                .or(Some(matches.len() - 1))
        } else {
            self.find
                .index
                .filter(|index| *index < matches.len())
                .or(Some(0))
        };
        self.find.matches = matches;
        self.find.signature = Some(signature);
        if options_changed {
            self.reveal_find_match();
        }
        cx.notify();
    }

    /// Scan both sides of the active diff. Matches are ordered by diff row, so
    /// next/previous walk the visible diff top to bottom; a context row is
    /// reported on each side (both halves show the same line).
    pub(in crate::app) fn sync_diff_find(&mut self, cx: &mut Context<Self>) {
        let Some(view) = self.active_file().and_then(|file| file.diff.clone()) else {
            self.find.diff_matches.clear();
            self.find.diff_lines.clear();
            self.find.diff_signature = None;
            return;
        };
        let query = self.find.query.read(cx).value().to_string();
        let case_sensitive = self.find.case_sensitive;
        let whole_word = self.find.whole_word;
        let regex = self.find.regex;
        let (path, view_id, rows_revision) = {
            let borrowed = view.borrow();
            (
                borrowed.diff.path.clone(),
                borrowed.id,
                borrowed.rows_revision,
            )
        };
        let signature = DiffFindSignature {
            path,
            view: view_id,
            rows_revision,
            query: query.clone(),
            case_sensitive,
            whole_word,
            regex,
        };
        if self.find.diff_signature.as_ref() == Some(&signature) {
            return;
        }
        let options_changed = self.find.diff_signature.as_ref().is_none_or(|previous| {
            previous.query != signature.query
                || previous.case_sensitive != case_sensitive
                || previous.whole_word != whole_word
                || previous.regex != regex
                || previous.view != signature.view
                || previous.path != signature.path
        });
        self.find.replaced = None;
        self.find.error = crate::find::query_error(&query, regex, whole_word);
        let (matches, lines) = {
            let borrowed = view.borrow();
            scan_diff_find(&borrowed.diff, &query, case_sensitive, whole_word, regex)
        };
        self.find.diff_matches = matches;
        self.find.diff_lines = lines;
        self.find.matches.clear();
        self.find.index = if self.find.diff_matches.is_empty() {
            None
        } else if options_changed {
            Some(0)
        } else {
            self.find
                .index
                .filter(|index| *index < self.find.diff_matches.len())
                .or(Some(0))
        };
        self.find.diff_signature = Some(signature);
        if options_changed {
            self.reveal_diff_find_match();
        }
        cx.notify();
    }

    /// Scroll the current diff match into view, expanding a collapsed
    /// unchanged region first so the row exists in the flattened list.
    pub(in crate::app) fn reveal_diff_find_match(&mut self) {
        let Some(view) = self.active_file().and_then(|file| file.diff.clone()) else {
            return;
        };
        let Some(entry) = self
            .find
            .index
            .and_then(|index| self.find.diff_matches.get(index).cloned())
        else {
            return;
        };
        let flat = {
            let mut borrowed = view.borrow_mut();
            if let Some(gap) = super::diff::diff_gap_for_row(&borrowed.diff, entry.row_index)
                && borrowed.collapsed_gaps.remove(&gap)
            {
                borrowed.rows_revision = borrowed.rows_revision.wrapping_add(1);
            }
            super::diff::diff_flat_index_for_row(
                &borrowed.diff,
                &borrowed.collapsed_gaps,
                entry.row_index,
            )
        };
        self.diff_scroll.scroll_to_item(flat, ScrollStrategy::Top);
    }

    /// Drop the cached matches and rescan immediately (query edit, toggles).
    pub(in crate::app) fn refresh_find(&mut self, cx: &mut Context<Self>) {
        self.find.signature = None;
        self.find.diff_signature = None;
        self.sync_find(cx);
        cx.notify();
    }

    pub(in crate::app) fn reveal_find_match(&mut self) {
        let Some(range) = self
            .find
            .index
            .and_then(|index| self.find.matches.get(index).cloned())
        else {
            return;
        };
        if let Some(file) = self.active_file_mut() {
            file.cursor = range.start;
        }
        self.reveal_editor_cursor();
    }

    pub(in crate::app) fn find_step(&mut self, forward: bool, cx: &mut Context<Self>) {
        self.sync_find(cx);
        let diff = self.find_is_diff();
        let total = if diff {
            self.find.diff_matches.len()
        } else {
            self.find.matches.len()
        };
        if total == 0 {
            return;
        }
        let next = match (self.find.index, forward) {
            (Some(index), true) => (index + 1) % total,
            (Some(index), false) => (index + total - 1) % total,
            (None, true) => 0,
            (None, false) => total - 1,
        };
        self.find.index = Some(next);
        if diff {
            self.reveal_diff_find_match();
        } else {
            self.reveal_find_match();
        }
        cx.notify();
    }

    pub(in crate::app) fn replace_current(&mut self, cx: &mut Context<Self>) {
        self.sync_find(cx);
        let replacement = self.find.replacement.read(cx).value().to_string();
        let query = self.find.query.read(cx).value().to_string();
        let Some(range) = self
            .find
            .index
            .and_then(|index| self.find.matches.get(index).cloned())
        else {
            return;
        };
        let options = SearchOptions {
            case_sensitive: self.find.case_sensitive,
            regex: self.find.regex,
            whole_word: self.find.whole_word,
            preserve_case: self.find.preserve_case,
            ..SearchOptions::default()
        };
        let Some(file) = self.active_file_mut() else {
            return;
        };
        if file.read_only {
            return;
        }
        let updated = match cob_search::replace_at(
            &file.text,
            range.start,
            range.end,
            &query,
            &replacement,
            &options,
        ) {
            Ok(updated) => updated,
            Err(error) => {
                file.error = Some(error.to_string());
                return;
            }
        };
        push_undo(file);
        let replacement_len = updated.len() - (file.text.len() - range.len());
        file.text = updated;
        file.cursor = range.start + replacement_len;
        file.selection_anchor = None;
        file.touch();
        file.tab_preview = false;
        self.refresh_find(cx);
        self.reveal_find_match();
        self.schedule_after_edit(cx);
        cx.notify();
    }

    pub(in crate::app) fn replace_all(&mut self, cx: &mut Context<Self>) {
        self.sync_find(cx);
        if self.find.matches.is_empty() {
            return;
        }
        let replacement = self.find.replacement.read(cx).value().to_string();
        let query = self.find.query.read(cx).value().to_string();
        let options = SearchOptions {
            case_sensitive: self.find.case_sensitive,
            regex: self.find.regex,
            whole_word: self.find.whole_word,
            preserve_case: self.find.preserve_case,
            ..SearchOptions::default()
        };
        let Some(file) = self.active_file_mut() else {
            return;
        };
        if file.read_only {
            return;
        }
        let (text, count) =
            match cob_search::replace_all_in_text(&file.text, &query, &replacement, &options) {
                Ok(result) => result,
                Err(error) => {
                    file.error = Some(error.to_string());
                    return;
                }
            };
        if count == 0 {
            return;
        }
        push_undo(file);
        // The replacement can change the byte length before the caret, so the
        // old offset may land inside a multi-byte character.
        file.cursor = editor_floor_char_boundary(&text, file.cursor);
        file.text = text;
        file.selection_anchor = None;
        file.touch();
        file.tab_preview = false;
        self.refresh_find(cx);
        self.find.index = None;
        self.find.replaced = Some(count);
        self.schedule_after_edit(cx);
        cx.notify();
    }

    /// A small square toggle (case / whole word) in the find bar.
    pub(in crate::app) fn find_option_button(
        &self,
        id: &'static str,
        label: &'static str,
        active: bool,
        option: FindOption,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        kit::option_button(
            div()
                .id(id)
                .px_1()
                .py_1()
                .rounded(px(self.theme.metrics().radius_sm))
                .flex_shrink_0()
                .text_xs()
                .text_color(rgba(if active {
                    self.theme.accent
                } else {
                    self.theme.muted
                })),
            &self.theme,
            active,
        )
        .on_click(cx.listener(move |this, _event, _window, cx| {
            match option {
                FindOption::Case => this.find.case_sensitive = !this.find.case_sensitive,
                FindOption::Word => this.find.whole_word = !this.find.whole_word,
                FindOption::Regex => this.find.regex = !this.find.regex,
                FindOption::PreserveCase => this.find.preserve_case = !this.find.preserve_case,
            }
            this.refresh_find(cx);
        }))
        .child(label)
        .into_any_element()
    }

    pub(in crate::app) fn render_find_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let total = self.find_total();
        let current = self.find.index.map(|index| index + 1).unwrap_or(0);
        let query = self.find.query.read(cx).value().to_string();
        let is_diff = self.find_is_diff();
        let count = if query.is_empty() {
            String::new()
        } else if let Some(error) = &self.find.error {
            format!("{}: {error}", self.tr("Invalid pattern", "正则无效"))
        } else if total == 0 {
            match self.find.replaced {
                Some(replaced) => {
                    format!("{} {replaced}", self.tr("Replaced", "已替换"))
                }
                None => self.tr("No results", "无结果").to_string(),
            }
        } else if total == crate::find::MAX_FIND_MATCHES {
            // The scan stops at the cap; showing a bare number would pretend
            // the list is complete.
            format!("{current}/{total}+")
        } else {
            format!("{current}/{total}")
        };
        let can_replace = total > 0 && !is_diff;
        let replace_label = self.tr("Replace", "替换");
        let replace_all_label = self.tr("Replace All", "全部替换");

        let options = vec![
            self.find_option_button(
                "find-case",
                "Aa",
                self.find.case_sensitive,
                FindOption::Case,
                cx,
            ),
            self.find_option_button(
                "find-word",
                "ab",
                self.find.whole_word,
                FindOption::Word,
                cx,
            ),
            self.find_option_button("find-regex", ".*", self.find.regex, FindOption::Regex, cx),
            self.find_option_button(
                "find-preserve",
                "AB",
                self.find.preserve_case,
                FindOption::PreserveCase,
                cx,
            ),
        ];
        // A diff is read-only, so it has no replace row and no expand arrow.
        let expand = (!is_diff).then(|| {
            (
                self.find.replace_open,
                Box::new(cx.listener(|this, _event, _window, cx| {
                    this.find.replace_open = !this.find.replace_open;
                    cx.notify();
                })) as kit::FindAction,
            )
        });
        let replace = (self.find.replace_open && !is_diff).then(|| {
            div()
                .flex()
                .items_center()
                .gap_1()
                .child(div().w(px(18.0)).flex_shrink_0())
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .child(self.find.replacement.clone()),
                )
                .child(self.find_text_button(
                    "find-replace-one",
                    replace_label,
                    can_replace,
                    false,
                    cx,
                ))
                .child(self.find_text_button(
                    "find-replace-all",
                    replace_all_label,
                    can_replace,
                    true,
                    cx,
                ))
                .into_any_element()
        });

        kit::find_bar(
            &self.theme,
            kit::FindBar {
                id: "find-bar",
                query: self.find.query.clone().into_any_element(),
                count: count.into(),
                prev: kit::FindNav {
                    id: "find-prev",
                    glyph: "↑",
                    enabled: total > 0,
                    action: Some(Box::new(cx.listener(|this, _event, _window, cx| {
                        this.find_step(false, cx);
                    }))),
                },
                next: kit::FindNav {
                    id: "find-next",
                    glyph: "↓",
                    enabled: total > 0,
                    action: Some(Box::new(cx.listener(|this, _event, _window, cx| {
                        this.find_step(true, cx);
                    }))),
                },
                close: Box::new(cx.listener(|this, _event, window, cx| {
                    this.close_find(window, cx);
                })),
                expand,
                options,
                replace,
                swallow_mouse: true,
                bounds: None,
            },
        )
    }

    pub(in crate::app) fn find_text_button(
        &self,
        id: &'static str,
        label: impl Into<SharedString>,
        enabled: bool,
        all: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let label: SharedString = label.into();
        div()
            .id(id)
            .px_2()
            .py_1()
            .rounded(px(self.theme.metrics().radius_sm))
            .flex_shrink_0()
            .text_xs()
            .text_color(rgba(if enabled {
                self.theme.text_secondary
            } else {
                self.theme.disabled
            }))
            .when(enabled, |this| {
                kit::toolbar_button(this, &self.theme).on_click(cx.listener(
                    move |this, _event, _window, cx| {
                        if all {
                            this.replace_all(cx);
                        } else {
                            this.replace_current(cx);
                        }
                    },
                ))
            })
            .child(label)
            .into_any_element()
    }
}

/// Scan both sides of `diff` for `query`, in visible row order. Returns the
/// navigation list and the per-line ranges the renderer paints. The scan stops
/// at [`crate::find::MAX_FIND_MATCHES`] so a pathological pattern cannot build
/// an unbounded list.
type DiffFindScan = (
    Vec<DiffFindMatch>,
    HashMap<(DiffSide, usize), Vec<Range<usize>>>,
);

fn scan_diff_find(
    diff: &FileDiff,
    query: &str,
    case_sensitive: bool,
    whole_word: bool,
    regex: bool,
) -> DiffFindScan {
    let mut matches = Vec::new();
    let mut lines: HashMap<(DiffSide, usize), Vec<Range<usize>>> = HashMap::new();
    if query.is_empty() {
        return (matches, lines);
    }
    for (row_index, row) in diff.rows.iter().enumerate() {
        for (side, line, text) in [
            (DiffSide::Old, row.old_line, row.old_text.as_deref()),
            (DiffSide::New, row.new_line, row.new_text.as_deref()),
        ] {
            let (Some(line), Some(text)) = (line, text) else {
                continue;
            };
            let found = crate::find::find_matches(text, query, case_sensitive, whole_word, regex);
            if found.is_empty() {
                continue;
            }
            lines
                .entry((side, line - 1))
                .or_default()
                .extend(found.iter().cloned());
            for range in found {
                matches.push(DiffFindMatch {
                    side,
                    line: line - 1,
                    range,
                    row_index,
                });
                if matches.len() >= crate::find::MAX_FIND_MATCHES {
                    return (matches, lines);
                }
            }
        }
    }
    (matches, lines)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diff_find_scans_both_sides_in_row_order() {
        let diff = FileDiff::build(
            "a.txt",
            "a.txt",
            false,
            Some(b"alpha\nbeta\ngamma\n".as_slice()),
            Some(b"alpha\nBETA\ngamma delta\n".as_slice()),
            false,
        );
        let (matches, lines) = scan_diff_find(&diff, "beta", false, false, false);
        assert_eq!(matches.len(), 2, "both sides report the line");
        assert_eq!(matches[0].side, DiffSide::Old);
        assert_eq!(matches[0].line, 1);
        assert_eq!(matches[0].range, 0..4);
        assert_eq!(matches[1].side, DiffSide::New);
        assert_eq!(matches[1].line, 1);
        assert_eq!(lines[&(DiffSide::Old, 1)], vec![0..4]);
        assert_eq!(lines[&(DiffSide::New, 1)], vec![0..4]);

        let (matches, lines) = scan_diff_find(&diff, "delta", false, false, false);
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].side, DiffSide::New);
        assert_eq!(matches[0].range, 6..11);
        assert!(!lines.contains_key(&(DiffSide::Old, 2)));
    }

    #[test]
    fn diff_find_honours_case_and_whole_word() {
        let diff = FileDiff::build(
            "a.txt",
            "a.txt",
            false,
            Some(b"Cat catalog\n".as_slice()),
            Some(b"Cat catalog\n".as_slice()),
            false,
        );
        let (matches, _) = scan_diff_find(&diff, "cat", false, false, false);
        assert_eq!(matches.len(), 4, "two sides x two occurrences");
        let (matches, _) = scan_diff_find(&diff, "cat", true, false, false);
        assert_eq!(
            matches.len(),
            2,
            "only the lowercase `catalog` on both sides"
        );
        let (matches, _) = scan_diff_find(&diff, "cat", false, true, false);
        assert_eq!(matches.len(), 2, "whole word finds `Cat` but not `catalog`");
        let (matches, _) = scan_diff_find(&diff, "cat", true, true, false);
        assert!(matches.is_empty(), "`cat` is not a whole word here");
    }
}
