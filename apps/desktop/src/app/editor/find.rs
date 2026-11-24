use super::*;

impl CobDeckApp {
    /// Open the find bar (and optionally its replace row) and focus the query.
    pub(in crate::app) fn open_find(
        &mut self,
        replace: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if replace {
            self.find.replace_open = true;
        }
        if !self.find.open {
            self.find.open = true;
            self.find.signature = None;
            // Seed the query with the current selection, the way VS Code does.
            // Multi-line selections would make a useless single-line query.
            if let Some(file) = self.active_file()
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
        self.find.error = None;
        self.find.index = None;
        self.find.signature = None;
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

    /// Drop the cached matches and rescan immediately (query edit, toggles).
    pub(in crate::app) fn refresh_find(&mut self, cx: &mut Context<Self>) {
        self.find.signature = None;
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
        let total = self.find.matches.len();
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
        self.reveal_find_match();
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

    pub(in crate::app) fn find_nav_button(
        &self,
        id: &'static str,
        glyph: &'static str,
        forward: bool,
        enabled: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .id(id)
            .px_1()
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
                        this.find_step(forward, cx);
                    },
                ))
            })
            .child(glyph)
            .into_any_element()
    }

    pub(in crate::app) fn render_find_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let total = self.find.matches.len();
        let current = self.find.index.map(|index| index + 1).unwrap_or(0);
        let query = self.find.query.read(cx).value().to_string();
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
        let can_replace = total > 0;
        let replace_label = self.tr("Replace", "替换");
        let replace_all_label = self.tr("Replace All", "全部替换");

        let mut bar =
            div()
                .id("find-bar")
                .absolute()
                .top_2()
                .right_2()
                .w(px(360.0))
                .p_2()
                .rounded(px(self.theme.metrics().radius_md))
                .bg(rgba(self.theme.panel_alt))
                .border_1()
                .border_color(rgba(self.theme.border_strong))
                .flex()
                .flex_col()
                .gap_1()
                // The bar sits above the editor pane, which focuses the editor on
                // any click; keep clicks inside it here.
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|_this, _event, _window, cx| {
                        cx.stop_propagation();
                    }),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .child(
                            kit::text_action(
                                div()
                                    .id("find-expand")
                                    .w(px(18.0))
                                    .flex_shrink_0()
                                    .text_xs()
                                    .text_color(rgba(self.theme.muted)),
                                &self.theme,
                                kit::ActionTone::Inherit,
                            )
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.find.replace_open = !this.find.replace_open;
                                cx.notify();
                            }))
                            .child(if self.find.replace_open { "▾" } else { "▸" }),
                        )
                        .child(div().flex_1().min_w(px(0.0)).child(self.find.query.clone()))
                        .child(self.find_option_button(
                            "find-case",
                            "Aa",
                            self.find.case_sensitive,
                            FindOption::Case,
                            cx,
                        ))
                        .child(self.find_option_button(
                            "find-word",
                            "ab",
                            self.find.whole_word,
                            FindOption::Word,
                            cx,
                        ))
                        .child(self.find_option_button(
                            "find-regex",
                            ".*",
                            self.find.regex,
                            FindOption::Regex,
                            cx,
                        ))
                        .child(self.find_option_button(
                            "find-preserve",
                            "AB",
                            self.find.preserve_case,
                            FindOption::PreserveCase,
                            cx,
                        ))
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_xs()
                                .text_color(rgba(self.theme.muted))
                                .child(count),
                        )
                        .child(self.find_nav_button("find-prev", "↑", false, total > 0, cx))
                        .child(self.find_nav_button("find-next", "↓", true, total > 0, cx))
                        .child(
                            kit::text_action(
                                div()
                                    .id("find-close")
                                    .px_1()
                                    .flex_shrink_0()
                                    .text_xs()
                                    .text_color(rgba(self.theme.muted)),
                                &self.theme,
                                kit::ActionTone::Inherit,
                            )
                            .on_click(cx.listener(|this, _event, window, cx| {
                                this.close_find(window, cx);
                            }))
                            .child("×"),
                        ),
                );
        if self.find.replace_open {
            bar = bar.child(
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
                    )),
            );
        }
        bar.into_any_element()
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
