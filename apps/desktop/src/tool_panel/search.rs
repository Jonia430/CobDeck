//! Virtualized file and content results. Keyboard navigation and pointer
//! activation resolve the same row, including after folding a group.

use super::*;
use crate::search_model::{SearchLocation, SearchToggle};
use gpui_kit::assets::IconName;
use gpui_kit::component::Selectable as _;
use gpui_kit::{FontWeight, HighlightStyle, ScrollStrategy, StyledText};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Row {
    Name(usize),
    Group(usize),
    Hit(usize, usize),
}

impl Row {
    fn target(self, data: &SearchToolData) -> Option<(String, Option<SearchLocation>)> {
        match self {
            Self::Name(i) => Some((data.hits.get(i)?.path.clone(), None)),
            Self::Group(_) => None,
            Self::Hit(i, j) => {
                let file = data.files.get(i)?;
                Some((file.path.clone(), Some(file.hits.get(j)?.location())))
            }
        }
    }
}

#[derive(Default)]
pub(super) struct SearchList {
    matcher: Option<Arc<cob_search::NameMatcher>>,
    collapsed: HashSet<usize>,
    rows: Arc<Vec<Row>>,
    selected: Option<usize>,
    scroll: UniformListScrollHandle,
}

impl SearchList {
    pub(super) fn update(&mut self, old: Option<&SearchToolData>, data: &SearchToolData) {
        let Some(old) = old.filter(|old| {
            old.ws_id == data.ws_id
                && old.mode == data.mode
                && old.query == data.query
                && old.options == data.options
        }) else {
            return self.reset(data);
        };
        if Arc::ptr_eq(&old.hits, &data.hits) && Arc::ptr_eq(&old.files, &data.files) {
            return;
        }
        if self.rows.is_empty() || (data.hits.is_empty() && data.files.is_empty()) {
            return self.reset(data);
        }
        // A watcher may insert files before the active one. Carry across
        // selection and folding by path, never by the old list index.
        let previous = self
            .selected
            .and_then(|i| self.rows.get(i))
            .copied()
            .and_then(|row| match row {
                Row::Name(i) => data
                    .hits
                    .iter()
                    .position(|h| h.path == old.hits[i].path)
                    .map(Row::Name),
                Row::Hit(i, j) => {
                    let file = &old.files[i];
                    let index = data.files.iter().position(|f| f.path == file.path)?;
                    let hits = &data.files[index].hits;
                    let occurrence = hits
                        .iter()
                        .position(|h| h.range == file.hits[j].range)
                        .unwrap_or_else(|| j.min(hits.len().saturating_sub(1)));
                    Some(Row::Hit(index, occurrence))
                }
                Row::Group(_) => None,
            });
        let folded: HashSet<_> = self
            .collapsed
            .iter()
            .filter_map(|&i| old.files.get(i).map(|f| &f.path))
            .collect();
        self.collapsed = data
            .files
            .iter()
            .enumerate()
            .filter_map(|(i, f)| folded.contains(&f.path).then_some(i))
            .collect();
        self.selected = None;
        self.rebuild(data);
        if let Some(i) = previous.and_then(|row| self.rows.iter().position(|r| *r == row)) {
            self.selected = Some(i);
        }
    }

    fn reset(&mut self, data: &SearchToolData) {
        *self = Self::default();
        if !data.hits.is_empty() {
            self.matcher = cob_search::NameMatcher::new(
                &data.query,
                &crate::app::name_search_options(data.options),
            )
            .ok()
            .map(Arc::new);
        }
        self.rebuild(data);
    }

    fn rebuild(&mut self, data: &SearchToolData) {
        let previous = self.selected.and_then(|i| self.rows.get(i)).copied();
        let mut rows = Vec::new();
        if data.mode == SearchMode::Names {
            rows.extend((0..data.hits.len()).map(Row::Name));
        } else {
            for (i, file) in data.files.iter().enumerate() {
                rows.push(Row::Group(i));
                if !self.collapsed.contains(&i) {
                    rows.extend((0..file.hits.len()).map(|j| Row::Hit(i, j)));
                }
            }
        }
        self.selected = previous
            .and_then(|row| rows.iter().position(|r| *r == row))
            .or_else(|| rows.iter().position(|row| !matches!(row, Row::Group(_))));
        self.rows = Arc::new(rows);
    }

    fn step(&mut self, down: bool) -> bool {
        let count = self.rows.len();
        let start = self
            .selected
            .unwrap_or(if down { count.saturating_sub(1) } else { 0 });
        for n in 1..=count {
            let i = if down {
                (start + n) % count
            } else {
                (start + count - n) % count
            };
            if !matches!(self.rows[i], Row::Group(_)) {
                self.selected = Some(i);
                self.scroll.scroll_to_item(i, ScrollStrategy::Nearest);
                return true;
            }
        }
        false
    }
}

impl ToolPanel {
    pub(crate) fn selected_search_target(&self) -> Option<(String, Option<SearchLocation>)> {
        let list = &self.search_list;
        list.rows.get(list.selected?)?.target(self.search.as_ref()?)
    }

    pub(crate) fn move_search_selection(&mut self, down: bool, cx: &mut Context<Self>) -> bool {
        if self.search_list.step(down) {
            cx.notify();
            true
        } else {
            false
        }
    }

    pub(super) fn search_groups_folded(&self) -> bool {
        self.search.as_ref().is_some_and(|data| {
            !data.files.is_empty() && self.search_list.collapsed.len() == data.files.len()
        })
    }

    pub(super) fn toggle_search_groups(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(data) = &self.search else { return };
        let list = &mut self.search_list;
        if list.collapsed.len() == data.files.len() {
            list.collapsed.clear();
        } else {
            list.collapsed = (0..data.files.len()).collect();
        }
        list.rebuild(data);
        list.scroll.scroll_to_item(0, ScrollStrategy::Top);
        data.input.update(cx, |input, cx| input.focus(window, cx));
        cx.notify();
    }

    fn click_result(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(data) = &self.search else { return };
        let list = &mut self.search_list;
        let Some(&row) = list.rows.get(ix) else {
            return;
        };
        if let Row::Group(group) = row {
            if !list.collapsed.remove(&group) {
                list.collapsed.insert(group);
            }
            list.rebuild(data);
            data.input.update(cx, |input, cx| input.focus(window, cx));
        } else if let Some((path, location)) = row.target(data) {
            list.selected = Some(ix);
            let owner = self.owner.clone();
            let ws_id = data.ws_id.clone();
            window.defer(cx, move |window, cx| {
                let _ = owner.update(cx, |app, cx| {
                    app.open_file_at(&ws_id, &path, location, window, cx)
                });
            });
        }
        cx.notify();
    }

    pub(super) fn search_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(data) = &self.search else {
            return div().size_full().into_any_element();
        };
        let mode = data.mode;
        let options = data.options;
        let muted = cx.theme().muted_foreground;
        let mode_button = |id: &'static str, target: SearchMode| {
            let owner = self.owner.clone();
            Button::new(id)
                .xsmall()
                .ghost()
                .selected(mode == target)
                .toggled(mode == target)
                .label(target.label())
                .on_click(move |_, window, cx| {
                    let owner = owner.clone();
                    window.defer(cx, move |window, cx| {
                        let _ = owner.update(cx, |app, cx| app.set_search_mode(target, window, cx));
                    });
                })
        };
        let option = |id: &'static str,
                      icon: IconName,
                      label: String,
                      active: bool,
                      toggle: SearchToggle| {
            let owner = self.owner.clone();
            Button::new(id)
                .xsmall()
                .ghost()
                .icon(icon)
                .accessibility_label(label.clone())
                .tooltip(label)
                .selected(active)
                .toggled(active)
                .on_click(move |_, window, cx| {
                    let owner = owner.clone();
                    window.defer(cx, move |window, cx| {
                        let _ = owner
                            .update(cx, |app, cx| app.toggle_search_option(toggle, window, cx));
                    });
                })
        };
        let has_query = !data.query.is_empty();
        let controls = v_flex()
            .w_full()
            .flex_shrink_0()
            .px_2()
            .pb_2()
            .gap_1()
            .child(
                Input::new(&data.input)
                    .small()
                    .cleanable(true)
                    .prefix(Icon::new(IconName::Search).xsmall().text_color(muted)),
            )
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .items_center()
                    .child(mode_button("v1-search-mode-names", SearchMode::Names))
                    .child(mode_button("v1-search-mode-content", SearchMode::Content))
                    .child(div().flex_1())
                    .when(mode == SearchMode::Names, |row| {
                        row.child(
                            option(
                                "search-fuzzy",
                                IconName::ScanSearch,
                                tr("模糊匹配文件名"),
                                options.fuzzy_enabled(),
                                SearchToggle::Fuzzy,
                            )
                            .disabled(options.whole_word || options.regex),
                        )
                    })
                    .child(option(
                        "v1-search-option-case",
                        IconName::CaseSensitive,
                        tr("区分大小写"),
                        options.case_sensitive,
                        SearchToggle::CaseSensitive,
                    ))
                    .child(option(
                        "v1-search-option-word",
                        IconName::WholeWord,
                        tr("全字匹配"),
                        options.whole_word,
                        SearchToggle::WholeWord,
                    ))
                    .child(option(
                        "v1-search-option-regex",
                        IconName::Regex,
                        tr("使用正则表达式"),
                        options.regex,
                        SearchToggle::Regex,
                    )),
            )
            .when(has_query && data.error.is_none(), |panel| {
                panel.child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .px_1()
                        .h(px(22.))
                        .items_center()
                        .gap_1()
                        .child(
                            Label::new(data.status.clone())
                                .flex_1()
                                .min_w_0()
                                .text_xs()
                                .text_color(muted)
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis(),
                        )
                        .children(data.elapsed.map(|elapsed| {
                            let ms = elapsed.as_millis();
                            let text = if ms >= 1000 {
                                format!("{:.1} s", elapsed.as_secs_f32())
                            } else {
                                format!("{ms} ms")
                            };
                            Label::new(text).text_xs().text_color(muted).flex_shrink_0()
                        }))
                        .when(data.searching, |row| {
                            let owner = self.owner.clone();
                            row.child(
                                Button::new("v1-search-cancel")
                                    .ghost()
                                    .xsmall()
                                    .icon(IconName::Square)
                                    .tooltip(tr("取消"))
                                    .on_click(move |_, window, cx| {
                                        let owner = owner.clone();
                                        window.defer(cx, move |_, cx| {
                                            let _ = owner
                                                .update(cx, |app, cx| app.cancel_search_now(cx));
                                        });
                                    }),
                            )
                        }),
                )
            })
            .children(data.error.as_ref().map(|error| {
                Label::new(error.clone())
                    .text_xs()
                    .text_color(cx.theme().danger)
                    .whitespace_normal()
                    .max_h(px(96.))
                    .overflow_hidden()
            }));

        let body = if !has_query {
            self.files_panel(cx)
        } else if self.search_list.rows.is_empty() {
            v_flex()
                .w_full()
                .pt_4()
                .gap_2()
                .items_center()
                .when(
                    !data.searching && data.error.is_none() && data.elapsed.is_some(),
                    |panel| {
                        panel
                            .child(Icon::new(IconName::SearchX).text_color(muted))
                            .child(
                                Label::new(tr("试试更短的关键词或调整匹配选项"))
                                    .text_xs()
                                    .text_color(muted),
                            )
                    },
                )
                .into_any_element()
        } else {
            self.search_results(data.clone(), cx)
        };
        v_flex()
            .size_full()
            .child(controls)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .child(body),
            )
            .into_any_element()
    }

    fn search_results(&self, data: SearchToolData, cx: &Context<Self>) -> AnyElement {
        let rows = self.search_list.rows.clone();
        let scroll = self.search_list.scroll.clone();
        let selected = self.search_list.selected;
        let matcher = self.search_list.matcher.clone();
        let panel = cx.entity().downgrade();
        let list = uniform_list("v1-search-hits", rows.len(), move |range, _, cx| {
            range
                .map(|ix| {
                    let row = rows[ix];
                    let panel = panel.clone();
                    let current = selected == Some(ix);
                    let hover = cx.theme().accent;
                    let muted = cx.theme().muted_foreground;
                    let container = h_flex()
                        .id(("search-result", ix))
                        .w_full()
                        .min_w_0()
                        .h(px(if data.mode == SearchMode::Names {
                            42.
                        } else {
                            27.
                        }))
                        .px_2()
                        .gap_1()
                        .items_center()
                        .cursor_pointer()
                        .border_l_2()
                        .border_color(muted.opacity(0.))
                        .when(current, |el| {
                            el.bg(cx.theme().primary.opacity(0.1))
                                .border_color(cx.theme().primary)
                        })
                        .when(!current, |el| el.hover(move |el| el.bg(hover)))
                        .on_click(move |_, window, cx| {
                            let _ =
                                panel.update(cx, |panel, cx| panel.click_result(ix, window, cx));
                        });
                    match row {
                        Row::Name(i) => {
                            let hit = &data.hits[i];
                            let folder = hit
                                .path
                                .rsplit_once('/')
                                .map(|(folder, _)| folder)
                                .unwrap_or(".");
                            let highlights = matcher
                                .as_ref()
                                .map(|m| m.highlights(&hit.path))
                                .unwrap_or_default();
                            let style = HighlightStyle {
                                color: Some(cx.theme().primary),
                                font_weight: Some(FontWeight::BOLD),
                                ..Default::default()
                            };
                            let part = |text: &str, start: usize| {
                                let end = start + text.len();
                                let ranges = highlights.iter().filter_map(|r| {
                                    let from = r.start.max(start);
                                    let to = r.end.min(end);
                                    (from < to).then(|| (from - start..to - start, style))
                                });
                                let styled = StyledText::new(text.to_string()).with_highlights(
                                    ranges.filter(|(r, _)| {
                                        text.is_char_boundary(r.start)
                                            && text.is_char_boundary(r.end)
                                    }),
                                );
                                div()
                                    .w_full()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .child(styled)
                            };
                            container
                                .child(
                                    Icon::new(if has_code_extension(&hit.name) {
                                        IconName::FileCode
                                    } else {
                                        IconName::FileText
                                    })
                                    .small()
                                    .text_color(muted),
                                )
                                .child(
                                    v_flex()
                                        .pl_1()
                                        .min_w_0()
                                        .flex_1()
                                        .child(
                                            part(
                                                &hit.name,
                                                hit.path.len().saturating_sub(hit.name.len()),
                                            )
                                            .text_sm()
                                            .font_semibold(),
                                        )
                                        .child(part(folder, 0).text_xs().text_color(muted)),
                                )
                        }
                        Row::Group(i) => {
                            let file = &data.files[i];
                            let expanded = matches!(rows.get(ix + 1), Some(Row::Hit(_, _)));
                            container
                                .child(
                                    Icon::new(if expanded {
                                        IconName::ChevronDown
                                    } else {
                                        IconName::ChevronRight
                                    })
                                    .xsmall()
                                    .text_color(muted),
                                )
                                .child(
                                    Label::new(file.name().to_string())
                                        .min_w_0()
                                        .text_xs()
                                        .font_semibold()
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_ellipsis(),
                                )
                                .child(
                                    Label::new(file.folder().to_string())
                                        .min_w_0()
                                        .flex_1()
                                        .text_xs()
                                        .text_color(muted)
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_ellipsis(),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .rounded_md()
                                        .px_1()
                                        .bg(cx.theme().muted)
                                        .text_xs()
                                        .text_color(muted)
                                        .child(file.hits.len().to_string()),
                                )
                        }
                        Row::Hit(i, j) => {
                            let hit = &data.files[i].hits[j];
                            let (text, highlight) = hit.excerpt(data.width);
                            let style = HighlightStyle {
                                background_color: Some(cx.theme().warning.opacity(0.28)),
                                font_weight: Some(FontWeight::SEMIBOLD),
                                ..Default::default()
                            };
                            let preview = StyledText::new(text)
                                .when(!highlight.is_empty(), |text| {
                                    text.with_highlights([(highlight, style)])
                                });
                            container
                                .child(
                                    div()
                                        .w(px(43.))
                                        .flex_shrink_0()
                                        .pr_1()
                                        .text_right()
                                        .text_xs()
                                        .text_color(muted)
                                        .child(hit.line.to_string()),
                                )
                                .child(
                                    div()
                                        .min_w_0()
                                        .flex_1()
                                        .text_xs()
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_ellipsis()
                                        .child(preview),
                                )
                        }
                    }
                    .into_any_element()
                })
                .collect::<Vec<_>>()
        })
        .size_full()
        .track_scroll(&scroll);
        v_flex()
            .size_full()
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(list)
                    .vertical_scrollbar(&scroll),
            )
            .when(selected.is_some(), |col| {
                col.child(
                    h_flex()
                        .flex_shrink_0()
                        .w_full()
                        .px_3()
                        .h(px(26.))
                        .border_t_1()
                        .border_color(cx.theme().border)
                        .child(
                            Label::new(tr("↑↓ 选择  ·  Enter 打开"))
                                .text_xs()
                                .text_color(cx.theme().muted_foreground),
                        ),
                )
            })
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arrow_keys_skip_file_groups_wrap_and_ignore_fully_folded_results() {
        let mut list = SearchList {
            rows: Arc::new(vec![
                Row::Group(0),
                Row::Hit(0, 0),
                Row::Group(1),
                Row::Hit(1, 0),
            ]),
            selected: Some(1),
            ..Default::default()
        };
        assert!(list.step(true));
        assert_eq!(list.selected, Some(3));
        assert!(list.step(true));
        assert_eq!(list.selected, Some(1));
        assert!(list.step(false));
        assert_eq!(list.selected, Some(3));
        list.rows = Arc::new(vec![Row::Group(0), Row::Group(1)]);
        list.selected = None;
        assert!(!list.step(true));
    }
}
