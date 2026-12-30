//! Subscribe to workspace events, guard queued callbacks and reload affected directories.

use super::DeckApp;
use crate::file_ops::parent_of;
use crate::prefs::Prefs;
use crate::server_backend::EventSubscription;
use crate::server_events::{
    BackfillDecision, EventDecision, ServerEventAction, ServerEventCursor, ServerEventGuard,
    WatchBatch, guard_is_current, subscription_topics,
};
use cob_fs::{Entry, FsError};
use gpui_kit::prelude::*;
use gpui_kit::*;
use std::collections::{HashMap, HashSet};

/// The visible dock has at most one current subscription. Its lifetime
/// belongs to the window, even when the active host is parked.
#[derive(Default)]
pub(super) struct SubscriptionState {
    stop: Option<async_channel::Sender<()>>,
    generation: u64,
}

impl SubscriptionState {
    fn start(
        &mut self,
        ui_workspace_id: &str,
        host_generation: u64,
    ) -> (ServerEventGuard, async_channel::Receiver<()>) {
        self.generation = self.generation.wrapping_add(1);
        let guard = ServerEventGuard {
            ui_workspace_id: ui_workspace_id.to_owned(),
            host_generation,
            task_generation: self.generation,
        };
        let (tx, rx) = async_channel::bounded(1);
        self.stop = Some(tx);
        (guard, rx)
    }

    fn stop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.try_send(());
        }
        self.generation = self.generation.wrapping_add(1);
    }

    fn finished(&mut self, guard: &ServerEventGuard) {
        if self.generation == guard.task_generation {
            self.stop = None;
            self.generation = self.generation.wrapping_add(1);
        }
    }
}

impl DeckApp {
    /// Invalidate UI work already queued by the previous subscription.
    pub(super) fn stop_file_updates(&mut self) {
        self.files_generation = self.files_generation.wrapping_add(1);
        self.stop_server_events();
    }

    pub(super) fn restart_file_updates(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.stop_file_updates();
        if self.tool_visible {
            self.start_server_events(window, cx);
        }
    }

    pub(super) fn stop_server_events(&mut self) {
        self.server_events.stop();
    }

    fn server_events_are_current(&self, guard: &ServerEventGuard) -> bool {
        guard_is_current(
            self.tool_visible,
            self.host_generation,
            &self.host.active_ws,
            self.server_events.generation,
            guard,
        )
    }

    /// Subscribe the active server workspace to files, Git and lag events.
    /// The task reloads snapshots once the subscription is in place, so a
    /// change between the initial listing and `events.subscribe` cannot be
    /// missed.
    fn start_server_events(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(server) = self.current_server_backend() else {
            return;
        };
        let (guard, stop_rx) = self
            .server_events
            .start(&self.host.active_ws, self.host_generation);
        let topics = subscription_topics();
        cx.spawn_in(window, async move |this, cx| {
            let mut subscription: EventSubscription =
                match server.subscribe_events(topics.clone()).resolve().await {
                    Ok(subscription) => subscription,
                    Err(error) => {
                        log::warn!("1.0 server events: subscribe failed: {error}");
                        let guard = guard.clone();
                        let _ = this.update_in(cx, move |this, _window, _cx| {
                            this.server_events.finished(&guard);
                        });
                        return;
                    }
                };
            // A stop requested while `events.subscribe` was in flight still
            // has to remove the server-side topic filter before exiting.
            if !matches!(stop_rx.try_recv(), Err(async_channel::TryRecvError::Empty)) {
                let _ = subscription.unsubscribe(Vec::new());
                return;
            }
            let mut cursor = ServerEventCursor::new(
                subscription.workspace_id().to_owned(),
                subscription.generation(),
                subscription.last_seq(),
            );
            let ready_guard = guard.clone();
            let ready = this
                .update_in(cx, move |this, window, cx| {
                    if !this.server_events_are_current(&ready_guard) {
                        return false;
                    }
                    if this.tool_visible {
                        this.reload_files(window, cx);
                        this.refresh_git_async(cx);
                    }
                    true
                })
                .unwrap_or(false);
            if !ready {
                let _ = subscription.unsubscribe(Vec::new());
                return;
            }
            loop {
                tokio::select! {
                    biased;
                    _ = stop_rx.recv() => {
                        let _ = subscription.unsubscribe(Vec::new());
                        return;
                    }
                    event = subscription.recv() => {
                        let Some(event) = event else {
                            // The connection or event channel closed. Leave
                            // state clean so a reconnected backend subscribes
                            // again instead of keeping a dead task.
                            let guard = guard.clone();
                            let _ = this.update_in(cx, move |this, _window, _cx| {
                                this.server_events.finished(&guard);
                            });
                            return;
                        };
                        match cursor.on_event(&event) {
                            EventDecision::Ignore => {}
                            EventDecision::Apply(action) => {
                                let guard = guard.clone();
                                let current = this
                                    .update_in(cx, move |this, window, cx| {
                                        if !this.server_events_are_current(&guard) {
                                            return false;
                                        }
                                        if this.tool_visible {
                                            this.apply_server_event_action(action, window, cx);
                                        }
                                        true
                                    })
                                    .unwrap_or(false);
                                if !current {
                                    let _ = subscription.unsubscribe(Vec::new());
                                    return;
                                }
                            }
                            EventDecision::Backfill { after_seq } => {
                                let result = tokio::select! {
                                    biased;
                                    _ = stop_rx.recv() => {
                                        let _ = subscription.unsubscribe(Vec::new());
                                        return;
                                    }
                                    result = subscription
                                        .events_since(after_seq, topics.clone())
                                        .resolve() => result,
                                };
                                match result {
                                    Ok(result) => match cursor.on_backfill(&result) {
                                        BackfillDecision::Ignore => {}
                                        BackfillDecision::Reset { .. } => {
                                            let guard = guard.clone();
                                            let current = this
                                                .update_in(cx, move |this, window, cx| {
                                                    if !this.server_events_are_current(&guard) {
                                                        return false;
                                                    }
                                                    if this.tool_visible {
                                                        this.apply_server_event_action(
                                                            ServerEventAction::ReloadAll,
                                                            window,
                                                            cx,
                                                        );
                                                    }
                                                    true
                                                })
                                                .unwrap_or(false);
                                            if !current {
                                                let _ = subscription.unsubscribe(Vec::new());
                                                return;
                                            }
                                        }
                                        BackfillDecision::Apply { actions, .. } => {
                                            if actions.is_empty() {
                                                continue;
                                            }
                                            let guard = guard.clone();
                                            let current = this
                                                .update_in(cx, move |this, window, cx| {
                                                    if !this.server_events_are_current(&guard) {
                                                        return false;
                                                    }
                                                    if this.tool_visible {
                                                        for action in actions {
                                                            this.apply_server_event_action(
                                                                action, window, cx,
                                                            );
                                                        }
                                                    }
                                                    true
                                                })
                                                .unwrap_or(false);
                                            if !current {
                                                let _ = subscription.unsubscribe(Vec::new());
                                                return;
                                            }
                                        }
                                    },
                                    Err(error) => {
                                        log::warn!(
                                            "1.0 server events: backfill failed: {error}"
                                        );
                                        cursor.on_backfill_error(event.seq);
                                        let guard = guard.clone();
                                        let current = this
                                            .update_in(cx, move |this, window, cx| {
                                                if !this.server_events_are_current(&guard) {
                                                    return false;
                                                }
                                                if this.tool_visible {
                                                    this.apply_server_event_action(
                                                        ServerEventAction::ReloadAll,
                                                        window,
                                                        cx,
                                                    );
                                                }
                                                true
                                            })
                                            .unwrap_or(false);
                                        if !current {
                                            let _ = subscription.unsubscribe(Vec::new());
                                            return;
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        })
        .detach();
    }

    pub(super) fn apply_server_event_action(
        &mut self,
        action: ServerEventAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            ServerEventAction::Files(batch) => self.handle_watch_batch(batch, window, cx),
            ServerEventAction::Git => self.refresh_git_async(cx),
            ServerEventAction::ReloadAll => {
                self.refresh_search_after_changes(
                    &WatchBatch {
                        overflow: true,
                        ..Default::default()
                    },
                    cx,
                );
                self.reload_files(window, cx);
                self.refresh_git_async(cx);
            }
        }
    }

    pub(super) fn handle_watch_batch(
        &mut self,
        batch: WatchBatch,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.refresh_search_after_changes(&batch, cx);
        if batch.overflow || !batch.tree_paths.is_empty() {
            let affected = self
                .current_space()
                .map(|space| {
                    if batch.overflow {
                        let mut dirs: Vec<_> = space.files.children.keys().cloned().collect();
                        dirs.sort();
                        dirs
                    } else {
                        loaded_dirs_for_watch(
                            &space.files.children,
                            &space.files.dirs,
                            &batch.tree_paths,
                        )
                    }
                })
                .unwrap_or_default();
            self.reload_watched_dirs(affected, window, cx);
        }
        if batch.git_changed {
            self.refresh_git_async(cx);
        }
    }

    /// Re-list only loaded directories affected by a coalesced structural
    /// event batch. The event is the source of truth: a preserved or coarse
    /// directory mtime must not suppress a visible change.
    fn reload_watched_dirs(
        &mut self,
        dirs: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if dirs.is_empty() || !self.tool_visible {
            return;
        }
        let Some(space) = self.current_space() else {
            return;
        };
        let Some(backend) = space.backend.clone() else {
            return;
        };
        let changed = dirs;

        let ws_id = self.host.active_ws.clone();
        let host_generation = self.host_generation;
        self.files_generation = self.files_generation.wrapping_add(1);
        let files_generation = self.files_generation;
        let show_hidden_files = cx.global::<Prefs>().show_hidden_files;
        cx.spawn_in(window, async move |this, cx| {
            let mut loaded = Vec::new();
            let mut missing = Vec::new();
            for dir in changed {
                match backend.list(&dir, show_hidden_files).resolve().await {
                    Ok(listing) => loaded.push((dir, listing.entries)),
                    Err(FsError::NotFound(_)) => missing.push(dir),
                    Err(_) => {}
                }
            }
            let _ = this.update_in(cx, |this, _window, cx| {
                if this.host_generation != host_generation
                    || !this.tool_visible
                    || this.host.active_ws != ws_id
                    || this.files_generation != files_generation
                {
                    return;
                }
                let Some(space) = this.host.spaces.get_mut(&ws_id) else {
                    return;
                };
                if loaded.is_empty() && missing.is_empty() {
                    return;
                }
                for dir in missing {
                    space.files.forget_subtree(&dir);
                }
                for (dir, entries) in loaded {
                    space.files.insert_children(&dir, entries);
                }
                space.files.rebuild(cx);
                this.refresh_tool_panels(cx);
                cx.notify();
            });
        })
        .detach();
    }
}

/// Return the loaded directories whose visible children can have changed.
/// This is an average O(1) lookup into the tree's current directory index. A
/// file inside a collapsed directory does not invalidate its loaded ancestor:
/// the ancestor's row is unchanged, and expanding it later reads fresh disk
/// contents.
fn loaded_dirs_for_watch(
    loaded_dirs: &HashMap<String, Vec<Entry>>,
    known_dirs: &HashSet<String>,
    paths: &[String],
) -> Vec<String> {
    fn vcs_metadata(path: &str) -> bool {
        path.split('/')
            .any(|component| matches!(component, ".git" | ".hg" | ".svn" | ".jj"))
    }

    fn direct_child<'a>(ancestor: &str, path: &'a str) -> &'a str {
        let rest = if ancestor.is_empty() {
            path
        } else {
            path.strip_prefix(ancestor)
                .and_then(|rest| rest.strip_prefix('/'))
                .unwrap_or(path)
        };
        rest.split('/').next().unwrap_or(rest)
    }

    let mut affected = HashSet::new();
    for path in paths {
        if path.is_empty() || vcs_metadata(path) {
            continue;
        }
        if loaded_dirs.contains_key(path) {
            affected.insert(path.to_string());
            let parent = parent_of(path);
            if loaded_dirs.contains_key(parent) {
                affected.insert(parent.to_string());
            }
            continue;
        }
        let mut ancestor = path.as_str();
        while !loaded_dirs.contains_key(ancestor) {
            if ancestor.is_empty() {
                break;
            }
            ancestor = parent_of(ancestor);
        }
        if !loaded_dirs.contains_key(ancestor) {
            continue;
        }
        // A direct child changes the visible row even when directory mtimes are
        // too coarse to change. A deep path under an already-known collapsed
        // child changes no visible row until that child is expanded.
        let child = direct_child(ancestor, path);
        let child_path = if ancestor.is_empty() {
            child.to_string()
        } else {
            format!("{ancestor}/{child}")
        };
        if parent_of(path) == ancestor || !known_dirs.contains(&child_path) {
            affected.insert(ancestor.to_string());
        }
    }
    let mut affected: Vec<_> = affected.into_iter().collect();
    affected.sort();
    affected
}

#[cfg(test)]
mod watch_tests {
    use super::{SubscriptionState, guard_is_current, loaded_dirs_for_watch};

    #[test]
    fn late_completion_cannot_clear_the_new_subscription() {
        let mut events = SubscriptionState::default();
        let (old, old_stop) = events.start("same-ui-root", 1);
        events.stop();
        assert_eq!(old_stop.try_recv(), Ok(()));
        let (current, stop) = events.start("same-ui-root", 2);
        events.finished(&old);
        assert!(!guard_is_current(
            true,
            2,
            "same-ui-root",
            events.generation,
            &old
        ));
        assert!(guard_is_current(
            true,
            2,
            "same-ui-root",
            events.generation,
            &current
        ));
        assert_eq!(stop.try_recv(), Err(async_channel::TryRecvError::Empty));
        events.stop();
        assert_eq!(stop.try_recv(), Ok(()));
        assert!(!guard_is_current(
            true,
            2,
            "same-ui-root",
            events.generation,
            &current
        ));
    }
    use std::collections::{HashMap, HashSet};
    #[test]
    fn only_loaded_directories_are_invalidated() {
        let loaded = HashMap::from([
            (String::new(), Vec::new()),
            ("tmp".to_string(), Vec::new()),
            ("target".to_string(), Vec::new()),
        ]);
        let known = HashSet::from([
            "tmp".to_string(),
            "target".to_string(),
            "target/deep".to_string(),
        ]);
        assert_eq!(
            loaded_dirs_for_watch(&loaded, &known, &["tmp/new.txt".to_string()]),
            vec!["tmp".to_string()]
        );
        assert_eq!(
            loaded_dirs_for_watch(&loaded, &known, &["target".to_string()]),
            vec!["".to_string(), "target".to_string()]
        );
        assert!(
            loaded_dirs_for_watch(&loaded, &known, &["target/deep/a.o".to_string()]).is_empty(),
            "an event inside a collapsed directory does not change a visible row"
        );
        assert!(
            loaded_dirs_for_watch(&loaded, &known, &[".git/index".to_string()]).is_empty(),
            "Git metadata is handled by the Git refresh, not the visible tree"
        );
        assert!(
            loaded_dirs_for_watch(&loaded, &known, &["vendor/.git/index".to_string()]).is_empty(),
            "nested VCS metadata is hidden at every level"
        );
    }

    #[test]
    fn a_deep_new_directory_invalidates_its_loaded_ancestor() {
        let loaded = HashMap::from([(String::new(), Vec::new()), ("src".to_string(), Vec::new())]);
        let known = HashSet::from(["src".to_string()]);

        assert_eq!(
            loaded_dirs_for_watch(&loaded, &known, &["src/new/deep/file.rs".to_string()]),
            vec!["src".to_string()]
        );
    }
}
