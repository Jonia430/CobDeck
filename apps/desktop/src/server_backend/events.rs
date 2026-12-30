//! Workspace topic subscriptions, live event filtering and replay.

use super::{ServerFs, map_client_error, pending};
use crate::backend::FsReply;
use cob_fs::FsError;
use cob_server_client::{Client, ClientError, EventView};
use cob_server_protocol::{
    EventsSinceParams, EventsSinceResult, METHOD_EVENTS_SINCE, UnsubscribeEventsResult,
};
use std::sync::Arc;

impl ServerFs {
    /// Subscribe this connection to workspace events and return a handle.
    ///
    /// The receiver is registered before `events.subscribe` is sent so an
    /// event pushed right after the subscribe reply is never missed. An empty
    /// `topics` list subscribes to every topic; repeating a subscription
    /// merges topics on the server.
    pub(crate) fn subscribe_events(&self, topics: Vec<String>) -> FsReply<EventSubscription> {
        let backend = self.clone();
        pending(async move {
            let client = backend
                .client
                .workspace_channel()
                .ok_or_else(|| map_client_error(ClientError::Closed, &backend.workspace.root))?;
            let wanted = topics.clone();
            let events = client
                .events_matching(move |event| wanted.is_empty() || wanted.contains(&event.topic))
                .await;
            let subscribed = client
                .subscribe_events_topics(&backend.workspace.id, topics.clone())
                .await
                .map_err(|error| map_client_error(error, &backend.workspace.root))?;
            Ok(EventSubscription {
                client,
                workspace_id: backend.workspace.id.clone(),
                root: backend.workspace.root.clone(),
                topics,
                generation: subscribed.generation,
                last_seq: subscribed.seq,
                events,
            })
        })
    }

    /// Remove topics from this connection's subscription for the bound
    /// workspace. An empty `topics` list removes the whole subscription.
    pub(crate) fn unsubscribe_events(
        &self,
        topics: Vec<String>,
    ) -> FsReply<UnsubscribeEventsResult> {
        let backend = self.clone();
        pending(async move {
            unsubscribe_client_events(
                &backend.client,
                &backend.workspace.id,
                topics,
                &backend.workspace.root,
            )
            .await
        })
    }

    /// Replay retained workspace events after `after_seq`, optionally filtered
    /// to `topics` (empty means every retained topic).
    pub(crate) fn events_since(
        &self,
        after_seq: u64,
        topics: Vec<String>,
    ) -> FsReply<EventsSinceResult> {
        let backend = self.clone();
        pending(async move {
            events_since_request(
                &backend.client,
                &backend.workspace.id,
                after_seq,
                topics,
                &backend.workspace.root,
            )
            .await
        })
    }
}

/// An active subscription to server-pushed events for one workspace.
///
/// Events arrive on the connection's shared broadcast channel; [`Self::recv`]
/// skips events whose payload names a different workspace. Server-side topic
/// filters apply to the whole connection, so call [`Self::unsubscribe`] when
/// the subscription is no longer needed. Dropping the handle only stops local
/// delivery; it does not send `events.unsubscribe`.
pub(crate) struct EventSubscription {
    client: Arc<Client>,
    workspace_id: String,
    root: String,
    topics: Vec<String>,
    generation: u64,
    last_seq: u64,
    events: tokio::sync::mpsc::UnboundedReceiver<EventView>,
}

impl EventSubscription {
    /// Workspace id this handle was subscribed to.
    pub(crate) fn workspace_id(&self) -> &str {
        &self.workspace_id
    }

    /// Workspace generation reported by `events.subscribe`.
    pub(crate) fn generation(&self) -> u64 {
        self.generation
    }

    /// Topics requested in `events.subscribe`; empty means all topics.
    pub(crate) fn topics(&self) -> &[String] {
        &self.topics
    }

    /// Sequence of the subscription position or the newest event received.
    pub(crate) fn last_seq(&self) -> u64 {
        self.last_seq
    }

    /// Await the next event for this workspace. Returns `None` once the
    /// client's event channel is closed.
    pub(crate) async fn recv(&mut self) -> Option<EventView> {
        loop {
            let event = self.events.recv().await?;
            if self.accepts(&event) {
                self.last_seq = self.last_seq.max(event.seq);
                return Some(event);
            }
        }
    }

    /// Return the next already-delivered event for this workspace, if any.
    pub(crate) fn try_recv(&mut self) -> Option<EventView> {
        loop {
            let event = self.events.try_recv().ok()?;
            if self.accepts(&event) {
                self.last_seq = self.last_seq.max(event.seq);
                return Some(event);
            }
        }
    }

    /// Remove topics from the connection's subscription for this workspace.
    /// An empty `topics` list removes the whole workspace subscription.
    pub(crate) fn unsubscribe(&self, topics: Vec<String>) -> FsReply<UnsubscribeEventsResult> {
        let client = self.client.clone();
        let workspace_id = self.workspace_id.clone();
        let root = self.root.clone();
        pending(
            async move { unsubscribe_client_events(&client, &workspace_id, topics, &root).await },
        )
    }

    /// Replay retained workspace events after `after_seq`, optionally filtered
    /// to `topics` (empty means every retained topic).
    pub(crate) fn events_since(
        &self,
        after_seq: u64,
        topics: Vec<String>,
    ) -> FsReply<EventsSinceResult> {
        let client = self.client.clone();
        let workspace_id = self.workspace_id.clone();
        let root = self.root.clone();
        pending(async move {
            events_since_request(&client, &workspace_id, after_seq, topics, &root).await
        })
    }

    fn accepts(&self, event: &EventView) -> bool {
        match event
            .payload
            .get("workspace_id")
            .and_then(|value| value.as_str())
        {
            Some(workspace) => workspace == self.workspace_id,
            None => true,
        }
    }
}

async fn unsubscribe_client_events(
    client: &Client,
    workspace_id: &str,
    topics: Vec<String>,
    path: &str,
) -> Result<UnsubscribeEventsResult, FsError> {
    client
        .unsubscribe_events_topics(workspace_id, topics)
        .await
        .map_err(|error| map_client_error(error, path))
}

async fn events_since_request(
    client: &Client,
    workspace_id: &str,
    after_seq: u64,
    topics: Vec<String>,
    path: &str,
) -> Result<EventsSinceResult, FsError> {
    let params = EventsSinceParams {
        workspace_id: workspace_id.to_string(),
        after_seq,
        topics,
    };
    client
        .request_typed(METHOD_EVENTS_SINCE, &params)
        .await
        .map_err(|error| map_client_error(error, path))
}
