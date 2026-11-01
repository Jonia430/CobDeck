//! Command palette: query model and the palette modal.
//!
//! Child module of `app`. Methods were moved out of `app.rs` mechanically and
//! still take `CobDeckApp`.

use super::*;

/// The palette paints a fixed window of rows. Results are capped to it so the
/// selection can never land on an item that is not visible, which used to let
/// Enter run a hidden entry.
pub(super) const PALETTE_VISIBLE_ROWS: usize = 12;

impl CobDeckApp {
    pub(super) fn open_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.palette_open = true;
        self.palette_query.clear();
        self.palette_results = palette_commands("");
        self.palette_results.truncate(PALETTE_VISIBLE_ROWS);
        self.palette_index = 0;
        self.palette_error = None;
        self.palette_busy = false;
        self.palette_generation += 1;
        self.palette_input.update(cx, |field, cx| field.clear(cx));
        let input = self.palette_input.clone();
        input.read(cx).focus(window);
        cx.notify();
    }

    pub(super) fn close_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.palette_open = false;
        self.palette_busy = false;
        self.palette_generation += 1;
        self.focus_active(window, cx);
        cx.notify();
    }

    pub(super) fn sync_palette(&mut self, cx: &mut Context<Self>) {
        if !self.palette_open {
            return;
        }
        let query = self.palette_input.read(cx).value().trim().to_string();
        if query == self.palette_query {
            return;
        }
        self.palette_query = query.clone();
        self.palette_index = 0;
        self.palette_error = None;
        let commands = palette_commands(&query);
        if let Some(term) = query.strip_prefix('?') {
            let term = term.trim().to_string();
            self.palette_results = commands;
            self.palette_busy = false;
            if term.chars().count() < 2 {
                return;
            }
            if let Some(remote) = self.active_remote_git() {
                self.palette_generation += 1;
                let generation = self.palette_generation;
                self.palette_busy = true;
                let command = format!(
                    "cd {} && grep -RInF --exclude-dir=.git --exclude-dir=node_modules --exclude-dir=target --exclude-dir=dist --binary-files=without-match -e {} . | head -100",
                    shq(&remote.root),
                    shq(&term)
                );
                let (tx, rx) = async_channel::bounded(1);
                runtime::runtime().spawn(async move {
                    let result = remote
                        .control
                        .exec(&command, Duration::from_secs(8), 1024 * 1024)
                        .await;
                    let _ = tx.send(result).await;
                });
                cx.spawn(async move |this, cx| {
                    let Ok(result) = rx.recv().await else {
                        return;
                    };
                    let _ = this.update(cx, |this, cx| {
                        if this.palette_generation != generation {
                            return;
                        }
                        this.palette_busy = false;
                        match result {
                            Ok(output) if !output.timed_out => {
                                let mut hits = Vec::new();
                                for line in output.stdout_text().lines().take(100) {
                                    let mut parts = line.splitn(3, ':');
                                    let Some(path) = parts.next() else {
                                        continue;
                                    };
                                    let Some(line_number) = parts.next() else {
                                        continue;
                                    };
                                    let preview = parts.next().unwrap_or("").trim();
                                    let path = path.strip_prefix("./").unwrap_or(path);
                                    if path.is_empty() {
                                        continue;
                                    }
                                    hits.push(PaletteItem::Content {
                                        path: path.to_string(),
                                        line: line_number.parse().unwrap_or(1),
                                        column: 1,
                                        preview: preview.chars().take(160).collect(),
                                    });
                                }
                                this.palette_results.extend(hits);
                            }
                            Ok(_) => {
                                this.palette_error = Some("remote search timed out".to_string())
                            }
                            Err(error) => this.palette_error = Some(format!("{error:#}")),
                        }
                        cx.notify();
                    });
                })
                .detach();
                cx.notify();
                return;
            }
            let Some(root) = self.workspaces.active_root() else {
                self.palette_error = Some("no workspace".to_string());
                return;
            };
            self.palette_generation += 1;
            let generation = self.palette_generation;
            self.palette_busy = true;
            let options = SearchOptions {
                hidden: self.file_tree.explorer.show_hidden,
                exclude: self.settings.search.exclude.clone(),
                ..SearchOptions::default()
            };
            let (tx, rx) = async_channel::bounded(1);
            std::thread::spawn(move || {
                let result = cob_search::search(root, &term, &options);
                let _ = tx.send_blocking(result);
            });
            cx.spawn(async move |this, cx| {
                let Ok(result) = rx.recv().await else {
                    return;
                };
                let _ = this.update(cx, |this, cx| {
                    if this.palette_generation != generation {
                        return;
                    }
                    this.palette_busy = false;
                    match result {
                        Ok(response) => {
                            this.palette_results
                                .extend(response.hits.into_iter().map(|hit| {
                                    PaletteItem::Content {
                                        path: hit.path,
                                        line: hit.line,
                                        column: hit.column,
                                        preview: hit.preview,
                                    }
                                }));
                            this.palette_results.truncate(PALETTE_VISIBLE_ROWS);
                            if response.timed_out {
                                this.palette_error =
                                    Some("search timed out; refine the query".to_string());
                            }
                        }
                        Err(error) => this.palette_error = Some(error.to_string()),
                    }
                    cx.notify();
                });
            })
            .detach();
            cx.notify();
            return;
        }

        let mut items = commands;
        items.truncate(PALETTE_VISIBLE_ROWS);
        if !query.is_empty() {
            if let Some(fs) = self.fs.as_ref() {
                match fs.find(&query, 30) {
                    Ok(hits) => {
                        items.extend(hits.into_iter().map(|hit| PaletteItem::File {
                            path: hit.path,
                            line: None,
                        }));
                    }
                    Err(error) => self.palette_error = Some(error.to_string()),
                }
            }
        }
        items.truncate(PALETTE_VISIBLE_ROWS);
        self.palette_results = items;
        self.palette_busy = false;
        cx.notify();
    }

    pub(super) fn palette_execute(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(item) = self.palette_results.get(index).cloned() else {
            return;
        };
        self.close_palette(window, cx);
        match item {
            PaletteItem::Command { command, .. } => match command {
                PaletteCommand::NewLocalWindow => {
                    if let Err(error) = self.open_local_window(cx) {
                        self.error = Some(error);
                    }
                }
                PaletteCommand::NewShell => {
                    self.spawn_local_tab(window, cx);
                }
                PaletteCommand::SplitRight => {
                    self.split_active(SplitDirection::Row, window, cx);
                }
                PaletteCommand::SplitDown => {
                    self.split_active(SplitDirection::Column, window, cx);
                }
                PaletteCommand::ToggleFiles => {
                    self.toggle_dock_tab(DockTab::Files, cx);
                }
                PaletteCommand::Git => {
                    self.show_dock_tab(DockTab::Git, cx);
                }
                PaletteCommand::ConnectSsh => {
                    self.open_ssh_picker(cx);
                }
                PaletteCommand::RefreshAgents => {
                    self.scan_agents(cx);
                }
                PaletteCommand::ExplainAgent => {
                    self.agent_explain_open = true;
                }
                PaletteCommand::Settings => {
                    self.open_settings(cx);
                }
            },
            PaletteItem::File { path, line } => {
                self.open_at(&path, line, window, cx);
            }
            PaletteItem::Content { path, line, .. } => {
                self.open_at(&path, Some(line), window, cx);
            }
        }
        cx.notify();
    }
}
