//! Desktop adapter that bridges one authoritative `cobdeck-server` session to
//! a local projection session.
//!
//! The server owns the only terminal grid. `cob-server-client`'s
//! [`AttachedSession`] rebuilds the mirror frame from the attach snapshot (or
//! the supplied resume frame plus replayed deltas) and applies validated
//! deltas; this module republishes that immutable [`Frame`] into the
//! [`SessionHandle`] through [`ProjectionPeer::publish_frame`]. It never parses
//! ANSI, never keeps a second terminal or grid, and never drives delta
//! application itself. Input and control commands from the handle are sent to
//! the server in order, one awaited RPC at a time, so bytes cannot be reordered.
//!
//! The driver task runs on [`crate::runtime::runtime`], not the GPUI executor.
//! It only holds a `Weak<SessionHandle>` so dropping the handle still triggers
//! the projection relay's `Kill` and detaches the remote session instead of
//! being kept alive by the driver.
//!
//! Local-only [`ProjectionCommand`] variants are ignored by this adapter:
//! `Scroll`, `ScrollToBottom`, `ScrollTo`, `Search`, `Focus`, `SetAgent`,
//! `MarkSeen`, `HoldPty`, `HoldResize`, `SetCellSize`, `SetLineTimestamps`,
//! `SetFrameInterval`, and `SetVisible`. They either belong to the local UI or
//! have no authoritative-server counterpart.
//!
//! A `Kill` (including the one the projection relay emits when the handle is
//! dropped) detaches the session with `session.detach`, leaving the remote
//! session alive. `ServerSessionControl::close` instead sends `session.close`
//! and stops the driver with [`ServerSessionEnd::Closed`].
//!
//! The latest applied frame, generation and acknowledged sequence are retained
//! in [`ServerSessionControl::resume_state`] so the next desktop wave can
//! reconnect with a fresh client and pass them as [`SessionResume`].

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};

use cob_agent::SessionStatus;
use cob_server_client::{Client, ClientError, SessionUpdate};
use cob_server_protocol::{SessionAttachParams, SessionEventDto, SessionInput};
use cob_session::{
    ProjectionCommand, ProjectionPeer, SessionEvent, SessionHandle, spawn_projection,
};
use cob_term_core::Frame;
use tokio::sync::watch;

/// State needed to resume a detached session without a fresh snapshot.
pub(crate) struct SessionResume {
    pub(crate) frame: Frame,
    pub(crate) generation: u64,
    pub(crate) last_acked_seq: u64,
}

impl Clone for SessionResume {
    fn clone(&self) -> Self {
        Self {
            frame: self.frame.clone(),
            generation: self.generation,
            last_acked_seq: self.last_acked_seq,
        }
    }
}

/// Final reason the session driver stopped.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ServerSessionEnd {
    Exited { code: Option<i32> },
    Detached,
    Closed,
    Disconnected(String),
}

struct ControlShared {
    client: Arc<Client>,
    session_id: String,
    resume: Mutex<Option<SessionResume>>,
    closing: AtomicBool,
    stop_tx: watch::Sender<bool>,
    end_tx: watch::Sender<Option<ServerSessionEnd>>,
}

impl ControlShared {
    fn set_resume(&self, resume: SessionResume) {
        *self
            .resume
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(resume);
    }

    fn finish(&self, end: ServerSessionEnd) {
        if self.end_tx.borrow().is_none() {
            self.end_tx.send_replace(Some(end));
        }
    }
}

/// Control side of one attached server session.
pub(crate) struct ServerSessionControl {
    shared: Arc<ControlShared>,
    end_rx: watch::Receiver<Option<ServerSessionEnd>>,
}

impl ServerSessionControl {
    /// Wait for the driver task to finish and return its final reason.
    ///
    /// Once the driver has ended, later calls return the same result.
    pub(crate) async fn wait(&self) -> ServerSessionEnd {
        let mut end_rx = self.end_rx.clone();
        loop {
            let current = end_rx.borrow_and_update().clone();
            if let Some(end) = current {
                return end;
            }
            if end_rx.changed().await.is_err() {
                return ServerSessionEnd::Disconnected("server session driver stopped".to_string());
            }
        }
    }

    /// Latest resume state applied to the mirror; `None` until a frame is
    /// published (the attach snapshot, replayed frame, or a pushed update).
    pub(crate) fn resume_state(&self) -> Option<SessionResume> {
        self.shared
            .resume
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_ref()
            .map(SessionResume::clone)
    }

    /// Close the authoritative session with `session.close`.
    ///
    /// On success the driver stops and finishes with
    /// [`ServerSessionEnd::Closed`].
    pub(crate) async fn close(&self) -> Result<(), ClientError> {
        if self.shared.closing.load(Ordering::SeqCst) {
            return Ok(());
        }
        self.shared
            .client
            .session_close(&self.shared.session_id)
            .await?;
        self.shared.closing.store(true, Ordering::SeqCst);
        self.shared.stop_tx.send_replace(true);
        Ok(())
    }
}

/// Spawn a projection session driven by an already handshaken server client.
///
/// `resume` selects resume mode and supplies the last applied mirror frame;
/// `None` attaches in snapshot mode. The driver task starts on the desktop
/// Tokio runtime and never blocks the caller.
pub(crate) fn spawn_server_session(
    client: Arc<Client>,
    session_id: String,
    label: String,
    resume: Option<SessionResume>,
) -> (Arc<SessionHandle>, ServerSessionControl) {
    let (handle, peer) = spawn_projection(label.clone());
    let handle = Arc::new(handle);
    let handle_weak = Arc::downgrade(&handle);

    let (stop_tx, stop_rx) = watch::channel(false);
    let (end_tx, end_rx) = watch::channel::<Option<ServerSessionEnd>>(None);
    let shared = Arc::new(ControlShared {
        client,
        session_id: session_id.clone(),
        resume: Mutex::new(None),
        closing: AtomicBool::new(false),
        stop_tx,
        end_tx,
    });
    let control = ServerSessionControl {
        shared: shared.clone(),
        end_rx,
    };

    crate::runtime::runtime().spawn(run_driver(
        shared,
        handle_weak,
        peer,
        session_id,
        label,
        resume,
        stop_rx,
    ));
    (handle, control)
}

async fn run_driver(
    shared: Arc<ControlShared>,
    handle: Weak<SessionHandle>,
    mut peer: ProjectionPeer,
    session_id: String,
    label: String,
    resume: Option<SessionResume>,
    mut stop_rx: watch::Receiver<bool>,
) {
    let end = drive(
        &shared,
        &handle,
        &mut peer,
        &session_id,
        &label,
        resume,
        &mut stop_rx,
    )
    .await;
    shared.finish(end);
}

enum Step {
    Update(Result<SessionUpdate, ClientError>),
    Command(Option<ProjectionCommand>),
    Stop,
}

async fn drive(
    shared: &Arc<ControlShared>,
    handle: &Weak<SessionHandle>,
    peer: &mut ProjectionPeer,
    session_id: &str,
    label: &str,
    resume: Option<SessionResume>,
    stop_rx: &mut watch::Receiver<bool>,
) -> ServerSessionEnd {
    let params = match &resume {
        Some(state) => SessionAttachParams {
            session_id: session_id.to_string(),
            last_acked_seq: Some(state.last_acked_seq),
            generation: Some(state.generation),
        },
        None => SessionAttachParams {
            session_id: session_id.to_string(),
            last_acked_seq: None,
            generation: None,
        },
    };
    let current = resume.as_ref().map(|state| state.frame.clone());
    let mut attached = match shared.client.attach_session(&params, current).await {
        Ok(attached) => attached,
        Err(error) => return disconnected(peer, session_id, label, error),
    };

    let initial_frame = attached.frame().clone();
    peer.publish_frame(initial_frame.clone());
    shared.set_resume(SessionResume {
        frame: initial_frame,
        generation: attached.generation(),
        last_acked_seq: attached.seq(),
    });

    loop {
        let step = tokio::select! {
            result = attached.recv() => Step::Update(result),
            command = peer.commands.recv() => Step::Command(command),
            _ = stop_rx.changed() => Step::Stop,
        };
        match step {
            Step::Stop => return ServerSessionEnd::Closed,
            Step::Update(Ok(SessionUpdate::Event(event))) => match event {
                SessionEventDto::Exited { code } => {
                    if let Some(handle) = handle.upgrade() {
                        let mut meta = (*handle.meta()).clone();
                        meta.status = SessionStatus::Exited;
                        meta.exit_code = code;
                        peer.publish_meta(meta);
                    }
                    peer.exit(code);
                    return ServerSessionEnd::Exited { code };
                }
                SessionEventDto::Error { message } => {
                    peer.emit_event(SessionEvent::Error(message));
                }
                SessionEventDto::Clipboard { text } => {
                    peer.emit_event(SessionEvent::Clipboard(text));
                }
                SessionEventDto::Bell => peer.emit_event(SessionEvent::Bell),
                SessionEventDto::Meta { title, cwd } => {
                    if let Some(handle) = handle.upgrade() {
                        let mut meta = (*handle.meta()).clone();
                        meta.title = Some(title);
                        if let Some(cwd) = cwd {
                            handle.report_cwd(PathBuf::from(cwd));
                        }
                        peer.publish_meta(meta);
                    }
                }
            },
            // Both `Delta { seq }` and a future snapshot-resync update carry
            // a freshly applied mirror frame; treat every non-event update the
            // same way so a parallel client change needs no edits here.
            Step::Update(Ok(_update)) => {
                let frame = attached.frame().clone();
                peer.publish_frame(frame.clone());
                shared.set_resume(SessionResume {
                    frame,
                    generation: attached.generation(),
                    last_acked_seq: attached.seq(),
                });
                let seq = attached.seq();
                match shared.client.session_ack(session_id, seq).await {
                    Ok(_) => {}
                    Err(error) => {
                        if let Some(end) = rpc_end(peer, session_id, label, error) {
                            return end;
                        }
                    }
                }
            }
            Step::Update(Err(error)) => {
                return disconnected(peer, session_id, label, error);
            }
            Step::Command(Some(command)) => {
                if let Some(end) =
                    handle_command(shared, peer, session_id, label, command, stop_rx).await
                {
                    return end;
                }
            }
            Step::Command(None) => {
                if shared.closing.load(Ordering::SeqCst) || *stop_rx.borrow() {
                    return ServerSessionEnd::Closed;
                }
                match shared.client.session_detach(session_id).await {
                    Ok(_) => return ServerSessionEnd::Detached,
                    Err(error) => {
                        if let Some(end) = rpc_end(peer, session_id, label, error) {
                            return end;
                        }
                        return ServerSessionEnd::Detached;
                    }
                }
            }
        }
    }
}

async fn handle_command(
    shared: &Arc<ControlShared>,
    peer: &ProjectionPeer,
    session_id: &str,
    label: &str,
    command: ProjectionCommand,
    stop_rx: &watch::Receiver<bool>,
) -> Option<ServerSessionEnd> {
    let client = &shared.client;
    match command {
        ProjectionCommand::Write(bytes) => {
            send_input(client, peer, session_id, label, SessionInput::bytes(&bytes)).await
        }
        ProjectionCommand::WritePointer(bytes) => {
            send_input(
                client,
                peer,
                session_id,
                label,
                SessionInput::pointer(&bytes),
            )
            .await
        }
        ProjectionCommand::WriteText(text) => {
            send_input(client, peer, session_id, label, SessionInput::text(text)).await
        }
        ProjectionCommand::Paste(text) => {
            send_input(client, peer, session_id, label, SessionInput::paste(text)).await
        }
        ProjectionCommand::Resize { cols, rows, .. } => {
            if cols == 0 || rows == 0 {
                return None;
            }
            match client.session_resize(session_id, cols, rows).await {
                Ok(_) => None,
                Err(error) => rpc_end(peer, session_id, label, error),
            }
        }
        ProjectionCommand::SetPalette(palette) => {
            match client.session_set_palette(session_id, palette.into()).await {
                Ok(_) => None,
                Err(error) => rpc_end(peer, session_id, label, error),
            }
        }
        ProjectionCommand::Kill => {
            if shared.closing.load(Ordering::SeqCst) || *stop_rx.borrow() {
                return Some(ServerSessionEnd::Closed);
            }
            match client.session_detach(session_id).await {
                Ok(_) => Some(ServerSessionEnd::Detached),
                Err(error) => match rpc_end(peer, session_id, label, error) {
                    Some(end) => Some(end),
                    None => Some(ServerSessionEnd::Detached),
                },
            }
        }
        // Local UI commands with no authoritative-server counterpart.
        ProjectionCommand::HoldPty(_)
        | ProjectionCommand::HoldResize(_)
        | ProjectionCommand::SetCellSize { .. }
        | ProjectionCommand::Scroll(_)
        | ProjectionCommand::ScrollToBottom
        | ProjectionCommand::ScrollTo(_)
        | ProjectionCommand::Search { .. }
        | ProjectionCommand::Focus(_)
        | ProjectionCommand::SetAgent { .. }
        | ProjectionCommand::MarkSeen
        | ProjectionCommand::SetLineTimestamps(_)
        | ProjectionCommand::SetFrameInterval(_)
        | ProjectionCommand::SetVisible(_) => None,
    }
}

async fn send_input(
    client: &Client,
    peer: &ProjectionPeer,
    session_id: &str,
    label: &str,
    input: SessionInput,
) -> Option<ServerSessionEnd> {
    match client.session_input(session_id, input).await {
        Ok(_) => None,
        Err(error) => rpc_end(peer, session_id, label, error),
    }
}

/// Classify one failed RPC: a closed connection ends the session, while any
/// other error is logged and the loop continues.
fn rpc_end(
    peer: &ProjectionPeer,
    session_id: &str,
    label: &str,
    error: ClientError,
) -> Option<ServerSessionEnd> {
    match error {
        ClientError::Closed => Some(disconnected(peer, session_id, label, ClientError::Closed)),
        error => {
            log::warn!("server session {session_id} ({label}) request failed: {error}");
            None
        }
    }
}

fn disconnected(
    peer: &ProjectionPeer,
    session_id: &str,
    label: &str,
    error: ClientError,
) -> ServerSessionEnd {
    let message = error.to_string();
    log::warn!("server session {session_id} ({label}) disconnected: {message}");
    peer.emit_event(SessionEvent::Error(message.clone()));
    ServerSessionEnd::Disconnected(message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::time::Duration;

    use cob_server_client::ClientIdentity;
    use cob_server_protocol::{
        ClientMessage, ErrorCode, METHOD_SESSION_ACK, METHOD_SESSION_ATTACH, METHOD_SESSION_CLOSE,
        METHOD_SESSION_DETACH, METHOD_SESSION_INPUT, METHOD_SESSION_RESIZE,
        METHOD_SESSION_SET_PALETTE, PROTOCOL_VERSION, PlatformInfo, ProtocolError, ServerMessage,
        SessionAckParams, SessionAttachMode, SessionAttachResult, SessionCloseParams,
        SessionDetachParams, SessionEventDto, SessionEventEnvelope, SessionInfo, SessionInput,
        SessionInputParams, SessionResizeParams, SessionSetPaletteParams, TOPIC_SESSION_EVENT,
        TOPIC_TERMINAL_DELTA, TerminalDeltaEnvelope, TerminalFrame, TerminalFrameDelta,
        TerminalPalette, decode, encode,
    };
    use cob_term_core::{CellData, Frame, FrameData, FrameDelta, Palette};
    use serde_json::Value;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, duplex};
    use tokio::sync::mpsc;
    use tokio::task::JoinHandle;

    const SESSION_ID: &str = "s-1";
    const LABEL: &str = "remote";
    const TIMEOUT: Duration = Duration::from_secs(5);

    fn session_info(session_id: &str) -> SessionInfo {
        SessionInfo {
            session_id: session_id.to_string(),
            label: "bash".to_string(),
            title: "bash".to_string(),
            cwd: Some("/srv".to_string()),
            shell_pid: Some(4242),
            cols: 4,
            rows: 2,
            running: true,
            exit_code: None,
        }
    }

    fn session_frame_data(generation: u64) -> FrameData {
        FrameData {
            cols: 4,
            rows: 2,
            cells: vec![CellData::default(); 8],
            wrapped_rows: vec![false; 2],
            cursor: Default::default(),
            display_offset: 0,
            history_size: 0,
            modes: Default::default(),
            generation,
            hyperlinks: Vec::new(),
            row_timestamps: Vec::new(),
        }
    }

    fn session_frame(cells: &[(usize, char)], generation: u64) -> Frame {
        let mut data = session_frame_data(generation);
        for (index, ch) in cells {
            data.cells[*index].ch = *ch;
        }
        data.into_frame()
    }

    fn delta_between(before: &Frame, after: &Frame) -> TerminalFrameDelta {
        TerminalFrameDelta::from(FrameDelta::diff(before, after).expect("same dimensions"))
    }

    fn snapshot_attach_result(
        session_id: &str,
        frame: Frame,
        seq: u64,
        generation: u64,
    ) -> SessionAttachResult {
        SessionAttachResult {
            session: session_info(session_id),
            mode: SessionAttachMode::Snapshot,
            snapshot: Some(TerminalFrame::from(frame)),
            seq,
            generation,
            deltas: Vec::new(),
        }
    }

    fn assert_frame_eq(actual: &Frame, expected: &Frame) {
        assert_eq!(
            FrameData::from_frame(actual),
            FrameData::from_frame(expected)
        );
    }

    fn delta_message(event_seq: u64, envelope: &TerminalDeltaEnvelope) -> ServerMessage {
        ServerMessage::Event {
            topic: TOPIC_TERMINAL_DELTA.to_string(),
            seq: event_seq,
            payload: serde_json::to_value(envelope).expect("serialize delta envelope"),
        }
    }

    fn event_message(event_seq: u64, session_id: &str, event: SessionEventDto) -> ServerMessage {
        let envelope = SessionEventEnvelope {
            session_id: session_id.to_string(),
            event,
        };
        ServerMessage::Event {
            topic: TOPIC_SESSION_EVENT.to_string(),
            seq: event_seq,
            payload: serde_json::to_value(envelope).expect("serialize event envelope"),
        }
    }

    async fn read_wire<R: AsyncBufReadExt + Unpin>(reader: &mut R) -> Option<Vec<u8>> {
        let mut frame = Vec::new();
        let read = reader.read_until(b'\n', &mut frame).await.ok()?;
        if read == 0 {
            return None;
        }
        if frame.last() == Some(&b'\n') {
            frame.pop();
        }
        if frame.last() == Some(&b'\r') {
            frame.pop();
        }
        Some(frame)
    }

    async fn send_wire<W: AsyncWriteExt + Unpin>(writer: &mut W, message: &ServerMessage) {
        let mut bytes = encode(message).expect("encode server message");
        bytes.push(b'\n');
        writer.write_all(&bytes).await.expect("write wire");
        writer.flush().await.expect("flush wire");
    }

    struct TestServer {
        outgoing: mpsc::UnboundedSender<ServerMessage>,
        requests: mpsc::UnboundedReceiver<(String, Value)>,
        reader_task: JoinHandle<()>,
        writer_task: JoinHandle<()>,
    }

    impl TestServer {
        fn push(&self, message: ServerMessage) {
            self.outgoing.send(message).expect("server writer alive");
        }

        fn try_next_request(&mut self) -> Result<(String, Value), mpsc::error::TryRecvError> {
            self.requests.try_recv()
        }

        async fn next_request(&mut self) -> (String, Value) {
            tokio::time::timeout(TIMEOUT, self.requests.recv())
                .await
                .expect("request timed out")
                .expect("request channel closed")
        }

        async fn expect_request(&mut self, method: &str) -> Value {
            let (actual, params) = self.next_request().await;
            assert_eq!(actual, method, "unexpected request params: {params}");
            params
        }

        async fn finish(self) {
            drop(self.outgoing);
            tokio::time::timeout(TIMEOUT, async move {
                let _ = self.reader_task.await;
                let _ = self.writer_task.await;
            })
            .await
            .expect("server tasks did not stop");
        }
    }

    /// Start a minimal scripted server that handshakes, records every request,
    /// replies from the script's `attach_result`/`errors`, and forwards pushed
    /// messages from [`TestServer::push`].
    async fn start_server(
        attach_result: SessionAttachResult,
        errors: HashMap<String, ProtocolError>,
    ) -> (Client, TestServer) {
        let (client_side, server_side) = duplex(256 * 1024);
        let (out_tx, mut out_rx) = mpsc::unbounded_channel::<ServerMessage>();
        let (request_tx, request_rx) = mpsc::unbounded_channel::<(String, Value)>();
        let (read_half, write_half) = tokio::io::split(server_side);

        let writer_task = tokio::spawn(async move {
            let mut writer = write_half;
            while let Some(message) = out_rx.recv().await {
                send_wire(&mut writer, &message).await;
            }
        });

        let errors = Arc::new(errors);
        let reader_out = out_tx.clone();
        let reader_task = tokio::spawn(async move {
            let mut reader = BufReader::new(read_half);
            let hello = read_wire(&mut reader).await.expect("hello frame");
            match decode::<ClientMessage>(&hello).expect("decode hello") {
                ClientMessage::Hello {
                    protocol_version, ..
                } => assert_eq!(protocol_version, PROTOCOL_VERSION),
                other => panic!("expected Hello, got {other:?}"),
            }
            let _ = reader_out.send(ServerMessage::Welcome {
                protocol_version: PROTOCOL_VERSION,
                server_version: "0.2.4".to_string(),
                platform: PlatformInfo {
                    os: "linux".to_string(),
                    arch: "x86_64".to_string(),
                },
                capabilities: vec!["session".to_string(), "terminal".to_string()],
                heartbeat_interval_ms: 15_000,
            });

            while let Some(frame) = read_wire(&mut reader).await {
                match decode::<ClientMessage>(&frame).expect("decode client message") {
                    ClientMessage::Request { id, method, params } => {
                        let _ = request_tx.send((method.clone(), params));
                        let reply =
                            if let Some(error) = errors.get(&method) {
                                ServerMessage::response_err(id, error.clone())
                            } else {
                                match method.as_str() {
                                    METHOD_SESSION_ATTACH => ServerMessage::response_ok(
                                        id,
                                        serde_json::to_value(&attach_result)
                                            .expect("serialize attach result"),
                                    ),
                                    METHOD_SESSION_INPUT
                                    | METHOD_SESSION_RESIZE
                                    | METHOD_SESSION_ACK
                                    | METHOD_SESSION_SET_PALETTE
                                    | METHOD_SESSION_DETACH
                                    | METHOD_SESSION_CLOSE => ServerMessage::response_ok(
                                        id,
                                        serde_json::to_value(
                                            cob_server_protocol::OperationResult::ok(),
                                        )
                                        .expect("serialize operation result"),
                                    ),
                                    _ => ServerMessage::response_err(
                                        id,
                                        ProtocolError::new(
                                            ErrorCode::UnknownMethod,
                                            format!("unknown method {method}"),
                                        ),
                                    ),
                                }
                            };
                        let _ = reader_out.send(reply);
                    }
                    ClientMessage::Ping { id } => {
                        let _ = reader_out.send(ServerMessage::Pong { id });
                    }
                    ClientMessage::Pong { .. } | ClientMessage::Cancel { .. } => {}
                    ClientMessage::Goodbye => break,
                    ClientMessage::Hello { .. } => panic!("duplicate hello"),
                }
            }
        });

        let (client, _welcome) = Client::connect(client_side, ClientIdentity::default())
            .await
            .expect("connect client");
        let server = TestServer {
            outgoing: out_tx,
            requests: request_rx,
            reader_task,
            writer_task,
        };
        (client, server)
    }

    async fn wait_frame(handle: &SessionHandle) -> Arc<Frame> {
        tokio::time::timeout(TIMEOUT, handle.wake().recv())
            .await
            .expect("frame wake timed out")
            .expect("frame wake channel closed");
        handle.frames().take().expect("published frame available")
    }

    async fn next_event(handle: &SessionHandle) -> SessionEvent {
        tokio::time::timeout(TIMEOUT, handle.events().recv())
            .await
            .expect("event timed out")
            .expect("event channel closed")
    }

    async fn wait_end(control: &ServerSessionControl) -> ServerSessionEnd {
        tokio::time::timeout(TIMEOUT, control.wait())
            .await
            .expect("session end timed out")
    }

    async fn expect_attach_params(server: &mut TestServer) -> SessionAttachParams {
        let params = server.expect_request(METHOD_SESSION_ATTACH).await;
        serde_json::from_value(params).expect("attach params")
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn snapshot_attach_publishes_frames_acks_delta_and_maps_events() {
        let frame0 = session_frame(&[], 10);
        let frame1 = session_frame(&[(0, 'A')], 11);
        let delta = delta_between(&frame0, &frame1);
        let attach_result = snapshot_attach_result(SESSION_ID, frame0.clone(), 5, 3);
        let (client, mut server) = start_server(attach_result, HashMap::new()).await;
        let (handle, control) = spawn_server_session(
            Arc::new(client),
            SESSION_ID.to_string(),
            LABEL.to_string(),
            None,
        );
        assert_eq!(handle.label(), LABEL);

        let params = expect_attach_params(&mut server).await;
        assert_eq!(params.session_id, SESSION_ID);
        assert_eq!(params.last_acked_seq, None);
        assert_eq!(params.generation, None);

        let frame = wait_frame(&handle).await;
        assert_frame_eq(&frame, &frame0);
        let state = control.resume_state().expect("resume state after attach");
        assert_eq!(state.generation, 3);
        assert_eq!(state.last_acked_seq, 5);
        assert_frame_eq(&state.frame, &frame0);

        server.push(delta_message(
            90,
            &TerminalDeltaEnvelope {
                session_id: SESSION_ID.to_string(),
                generation: 3,
                seq: 6,
                delta,
            },
        ));
        let params = server.expect_request(METHOD_SESSION_ACK).await;
        let ack: SessionAckParams = serde_json::from_value(params).expect("ack params");
        assert_eq!(ack.session_id, SESSION_ID);
        assert_eq!(ack.seq, 6);
        let frame = wait_frame(&handle).await;
        assert_frame_eq(&frame, &frame1);
        let state = control.resume_state().expect("resume state after delta");
        assert_eq!(state.generation, 3);
        assert_eq!(state.last_acked_seq, 6);
        assert_frame_eq(&state.frame, &frame1);

        server.push(event_message(91, SESSION_ID, SessionEventDto::Bell));
        server.push(event_message(
            92,
            SESSION_ID,
            SessionEventDto::Clipboard {
                text: "copied".to_string(),
            },
        ));
        server.push(event_message(
            93,
            SESSION_ID,
            SessionEventDto::Error {
                message: "boom".to_string(),
            },
        ));
        server.push(event_message(
            94,
            SESSION_ID,
            SessionEventDto::Meta {
                title: "build".to_string(),
                cwd: Some("/work".to_string()),
            },
        ));

        match next_event(&handle).await {
            SessionEvent::Bell => {}
            other => panic!("expected Bell, got {other:?}"),
        }
        match next_event(&handle).await {
            SessionEvent::Clipboard(text) => assert_eq!(text, "copied"),
            other => panic!("expected Clipboard, got {other:?}"),
        }
        match next_event(&handle).await {
            SessionEvent::Error(message) => assert_eq!(message, "boom"),
            other => panic!("expected Error, got {other:?}"),
        }
        match next_event(&handle).await {
            SessionEvent::Meta => {}
            other => panic!("expected Meta, got {other:?}"),
        }
        assert_eq!(handle.meta().title.as_deref(), Some("build"));
        assert_eq!(handle.current_dir(), Some(PathBuf::from("/work")));
        assert_eq!(
            control.resume_state().expect("state").last_acked_seq,
            6,
            "events must not advance or acknowledge the delta sequence"
        );
        assert!(server.try_next_request().is_err());

        drop(handle);
        drop(control);
        server.finish().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn resume_attach_replays_deltas_and_acks_the_next_push() {
        let base = session_frame(&[], 20);
        let replayed_one = session_frame(&[(1, 'R')], 21);
        let replayed_two = session_frame(&[(1, 'R'), (2, 'E')], 22);
        let pushed = session_frame(&[(1, 'R'), (2, 'E'), (3, 'S')], 23);
        let result = SessionAttachResult {
            session: session_info(SESSION_ID),
            mode: SessionAttachMode::Resume,
            snapshot: None,
            seq: 8,
            generation: 4,
            deltas: vec![
                TerminalDeltaEnvelope {
                    session_id: SESSION_ID.to_string(),
                    generation: 4,
                    seq: 7,
                    delta: delta_between(&base, &replayed_one),
                },
                TerminalDeltaEnvelope {
                    session_id: SESSION_ID.to_string(),
                    generation: 4,
                    seq: 8,
                    delta: delta_between(&replayed_one, &replayed_two),
                },
            ],
        };
        let push = TerminalDeltaEnvelope {
            session_id: SESSION_ID.to_string(),
            generation: 4,
            seq: 9,
            delta: delta_between(&replayed_two, &pushed),
        };

        let (client, mut server) = start_server(result, HashMap::new()).await;
        let (handle, control) = spawn_server_session(
            Arc::new(client),
            SESSION_ID.to_string(),
            LABEL.to_string(),
            Some(SessionResume {
                frame: base,
                generation: 4,
                last_acked_seq: 6,
            }),
        );

        let params = expect_attach_params(&mut server).await;
        assert_eq!(params.session_id, SESSION_ID);
        assert_eq!(params.last_acked_seq, Some(6));
        assert_eq!(params.generation, Some(4));

        let frame = wait_frame(&handle).await;
        assert_frame_eq(&frame, &replayed_two);
        let state = control.resume_state().expect("resume state after replay");
        assert_eq!(state.generation, 4);
        assert_eq!(state.last_acked_seq, 8);
        assert_frame_eq(&state.frame, &replayed_two);
        assert!(server.try_next_request().is_err());

        server.push(delta_message(12, &push));
        let params = server.expect_request(METHOD_SESSION_ACK).await;
        let ack: SessionAckParams = serde_json::from_value(params).expect("ack params");
        assert_eq!(ack.session_id, SESSION_ID);
        assert_eq!(ack.seq, 9);
        let frame = wait_frame(&handle).await;
        assert_frame_eq(&frame, &pushed);
        assert_eq!(control.resume_state().expect("state").last_acked_seq, 9);

        drop(handle);
        drop(control);
        server.finish().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn outbound_commands_map_to_ordered_server_rpcs() {
        let frame0 = session_frame(&[], 1);
        let attach_result = snapshot_attach_result(SESSION_ID, frame0.clone(), 1, 1);
        let (client, mut server) = start_server(attach_result, HashMap::new()).await;
        let (handle, control) = spawn_server_session(
            Arc::new(client),
            SESSION_ID.to_string(),
            LABEL.to_string(),
            None,
        );
        let params = expect_attach_params(&mut server).await;
        assert_eq!(params.session_id, SESSION_ID);
        let frame = wait_frame(&handle).await;
        assert_frame_eq(&frame, &frame0);

        let palette = Palette::default();
        handle.write(b"a");
        handle.write(b"b");
        handle.write_text("t");
        handle.paste("p");
        handle.write_pointer(b"q");
        handle.resize(0, 24);
        handle.resize(80, 0);
        handle.resize(0, 0);
        handle.resize(100, 30);
        handle.set_palette(palette);

        for expected in [
            SessionInput::bytes(b"a"),
            SessionInput::bytes(b"b"),
            SessionInput::text("t"),
            SessionInput::paste("p"),
            SessionInput::pointer(b"q"),
        ] {
            let params = server.expect_request(METHOD_SESSION_INPUT).await;
            let params: SessionInputParams =
                serde_json::from_value(params).expect("session.input params");
            assert_eq!(params.session_id, SESSION_ID);
            assert_eq!(params.input, expected);
        }

        let params = server.expect_request(METHOD_SESSION_RESIZE).await;
        let params: SessionResizeParams =
            serde_json::from_value(params).expect("session.resize params");
        assert_eq!(
            (params.session_id.as_str(), params.cols, params.rows),
            (SESSION_ID, 100, 30)
        );

        let params = server.expect_request(METHOD_SESSION_SET_PALETTE).await;
        let params: SessionSetPaletteParams =
            serde_json::from_value(params).expect("session.set_palette params");
        assert_eq!(params.session_id, SESSION_ID);
        assert_eq!(params.palette, TerminalPalette::from(palette));
        assert!(
            server.try_next_request().is_err(),
            "zero-size resizes must not send session.resize"
        );

        drop(handle);
        drop(control);
        server.finish().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn dropping_the_handle_detaches_instead_of_closing() {
        let frame0 = session_frame(&[], 1);
        let attach_result = snapshot_attach_result(SESSION_ID, frame0.clone(), 1, 1);
        let (client, mut server) = start_server(attach_result, HashMap::new()).await;
        let (handle, control) = spawn_server_session(
            Arc::new(client),
            SESSION_ID.to_string(),
            LABEL.to_string(),
            None,
        );
        expect_attach_params(&mut server).await;
        let frame = wait_frame(&handle).await;
        assert_frame_eq(&frame, &frame0);

        drop(handle);
        let params = server.expect_request(METHOD_SESSION_DETACH).await;
        let params: SessionDetachParams =
            serde_json::from_value(params).expect("session.detach params");
        assert_eq!(params.session_id, SESSION_ID);
        assert_eq!(wait_end(&control).await, ServerSessionEnd::Detached);
        assert_eq!(wait_end(&control).await, ServerSessionEnd::Detached);
        assert!(
            server.try_next_request().is_err(),
            "detach must not be followed by session.close"
        );

        drop(control);
        server.finish().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn close_sends_session_close_and_ends_closed() {
        let frame0 = session_frame(&[], 1);
        let attach_result = snapshot_attach_result(SESSION_ID, frame0.clone(), 1, 1);
        let (client, mut server) = start_server(attach_result, HashMap::new()).await;
        let (handle, control) = spawn_server_session(
            Arc::new(client),
            SESSION_ID.to_string(),
            LABEL.to_string(),
            None,
        );
        expect_attach_params(&mut server).await;
        let frame = wait_frame(&handle).await;
        assert_frame_eq(&frame, &frame0);

        control.close().await.expect("close succeeds");
        let params = server.expect_request(METHOD_SESSION_CLOSE).await;
        let params: SessionCloseParams =
            serde_json::from_value(params).expect("session.close params");
        assert_eq!(params.session_id, SESSION_ID);
        assert_eq!(wait_end(&control).await, ServerSessionEnd::Closed);
        assert_eq!(wait_end(&control).await, ServerSessionEnd::Closed);
        assert!(
            server.try_next_request().is_err(),
            "close must not detach after closing"
        );

        drop(handle);
        drop(control);
        server.finish().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn exited_event_updates_meta_and_ends_with_exit_code() {
        let frame0 = session_frame(&[], 1);
        let attach_result = snapshot_attach_result(SESSION_ID, frame0.clone(), 1, 1);
        let (client, mut server) = start_server(attach_result, HashMap::new()).await;
        let (handle, control) = spawn_server_session(
            Arc::new(client),
            SESSION_ID.to_string(),
            LABEL.to_string(),
            None,
        );
        expect_attach_params(&mut server).await;
        let frame = wait_frame(&handle).await;
        assert_frame_eq(&frame, &frame0);

        server.push(event_message(
            50,
            SESSION_ID,
            SessionEventDto::Exited { code: Some(7) },
        ));
        assert_eq!(
            wait_end(&control).await,
            ServerSessionEnd::Exited { code: Some(7) }
        );

        let meta = handle.meta();
        assert_eq!(meta.status, SessionStatus::Exited);
        assert_eq!(meta.exit_code, Some(7));

        let mut saw_meta = false;
        let exited = loop {
            match next_event(&handle).await {
                SessionEvent::Meta => saw_meta = true,
                SessionEvent::Exited { code } => break code,
                other => panic!("unexpected event: {other:?}"),
            }
        };
        assert!(saw_meta, "exited event publishes updated meta first");
        assert_eq!(exited, Some(7));

        let state = control.resume_state().expect("resume state");
        assert_eq!(
            state.last_acked_seq, 1,
            "events must not advance the delta sequence"
        );
        assert_frame_eq(&state.frame, &frame0);
        assert!(
            server.try_next_request().is_err(),
            "events must not send requests"
        );

        drop(handle);
        drop(control);
        server.finish().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn attach_failure_reports_error_and_ends_disconnected() {
        let frame0 = session_frame(&[], 1);
        let attach_result = snapshot_attach_result(SESSION_ID, frame0, 1, 1);
        let mut errors = HashMap::new();
        errors.insert(
            METHOD_SESSION_ATTACH.to_string(),
            ProtocolError::new(ErrorCode::NotFound, "no such session"),
        );
        let (client, mut server) = start_server(attach_result, errors).await;
        let (handle, control) = spawn_server_session(
            Arc::new(client),
            SESSION_ID.to_string(),
            LABEL.to_string(),
            None,
        );

        let params = expect_attach_params(&mut server).await;
        assert_eq!(params.session_id, SESSION_ID);
        let end = wait_end(&control).await;
        let message = match end {
            ServerSessionEnd::Disconnected(message) => message,
            other => panic!("expected Disconnected, got {other:?}"),
        };
        assert!(message.contains("no such session"), "{message}");
        match next_event(&handle).await {
            SessionEvent::Error(event_message) => assert_eq!(event_message, message),
            other => panic!("expected Error event, got {other:?}"),
        }
        assert!(control.resume_state().is_none());
        assert!(handle.frames().peek().is_none());

        drop(handle);
        drop(control);
        server.finish().await;
    }
}
