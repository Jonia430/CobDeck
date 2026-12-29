use crate::app::DeckApp;
use cob_control_cli::dispatch::WaitState;
use cob_control_protocol::*;
use gpui_kit::AnyWindowHandle;
use gpui_kit::{App, Context, Global, WeakEntity};
use std::{io, path::PathBuf, time::Duration};
use std::{sync::Arc, time::Instant};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;

struct Route {
    app: WeakEntity<DeckApp>,
    handle: AnyWindowHandle,
}
struct Service {
    listener: Option<tokio::task::JoinHandle<()>>,
    endpoint: String,
    discovery: PathBuf,
    windows: Vec<Route>,
    // Credentials follow a live local PTY across view rebuilds, never disk.
    tokens: std::collections::HashMap<(String, String), String>,
}
impl Global for Service {}
impl Drop for Service {
    fn drop(&mut self) {
        if let Some(task) = self.listener.take() {
            task.abort();
        }
        let _ = std::fs::remove_file(&self.discovery);
    }
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Frame {
    token: String,
    caller: String,
    workspace_id: Option<String>,
    request: Envelope,
}

pub(crate) struct Query {
    pub caller: String,
    pub workspace_id: Option<String>,
    pub command: ControlCommand,
    pub token: Option<String>, // None only after admin authentication
}
type Reply = Result<ControlResult, ControlError>;
struct Job {
    query: Arc<Query>,
    wait: WaitState,
    elapsed: Duration,
    reply: oneshot::Sender<(Result<Option<ControlResult>, ControlError>, WaitState)>,
}

pub fn register(handle: AnyWindowHandle, cx: &mut Context<DeckApp>) {
    let window = cx.weak_entity();
    if cx.has_global::<Service>() {
        let windows = &mut cx.global_mut::<Service>().windows;
        windows.retain(|w| w.app.upgrade().is_some());
        windows.push(Route {
            app: window,
            handle,
        });
    }
}

pub(crate) fn launch(
    cx: &App,
    pane: &str,
    token: &str,
) -> Option<cob_server_protocol::LocalControl> {
    let service = cx.try_global::<Service>()?;
    Some(cob_server_protocol::LocalControl {
        endpoint: service.endpoint.parse().ok()?,
        token: token.into(),
        pane_id: pane.into(),
        exe: std::env::current_exe().ok()?.to_str()?.to_owned(),
    })
}

pub(crate) fn session_token(cx: &App, pane: &str, session: &str) -> Option<String> {
    cx.try_global::<Service>()?
        .tokens
        .get(&(pane.into(), session.into()))
        .cloned()
}

pub(crate) fn set_session_token(cx: &mut App, pane: &str, session: &str, token: Option<String>) {
    if cx.has_global::<Service>() {
        let tokens = &mut cx.global_mut::<Service>().tokens;
        let key = (pane.to_owned(), session.to_owned());
        if let Some(token) = token {
            tokens.insert(key, token);
        } else {
            tokens.remove(&key);
        }
    }
}

pub fn install(cx: &mut App) {
    install_in(cx, crate::prefs::ensure_state_dir());
}

// Resolve a unique caller before any host operation, and again before applying
// the result of an asynchronous directory lookup.
fn route(
    cx: &App,
    query: &Query,
) -> Result<(gpui_kit::Entity<DeckApp>, AnyWindowHandle, ControlResult), ControlError> {
    let mut found = None;
    for route in &cx.global::<Service>().windows {
        let Some(app) = route.app.upgrade() else {
            continue;
        };
        if let Some(answer) = app.read(cx).control_snapshot(query, cx) {
            if found.is_some() {
                return Err(denied());
            }
            found = Some((app, route.handle, answer?));
        }
    }
    found.ok_or_else(denied)
}

pub(crate) fn install_in(cx: &mut App, dir: PathBuf) {
    let (tx, rx) = async_channel::bounded::<Job>(32);
    let runtime = crate::runtime::runtime();
    let _guard = runtime.enter();
    let (mut service, listener, admin) = match bind(dir) {
        Ok(bound) => bound,
        Err(e) => {
            log::warn!("local control unavailable: {e}");
            return;
        }
    };
    service.listener = Some(runtime.spawn(serve(listener, admin, tx)));
    cx.set_global(service);
    cx.spawn(async move |cx| {
        while let Ok(Job {
            query,
            reply,
            mut wait,
            elapsed,
        }) = rx.recv().await
        {
            if reply.is_closed() {
                continue;
            }
            let mut validated = None;
            if matches!(
                query.command,
                ControlCommand::Split(_) | ControlCommand::NewTab(_)
            ) {
                let lookup = cx.update(|cx| {
                    let (app, _, ControlResult::List(list)) = route(cx, &query)? else {
                        return Err(denied());
                    };
                    app.read(cx).control_directory(&query, &list)
                });
                let (client, path) = match lookup {
                    Ok(pair) => pair,
                    Err(e) => {
                        let _ = reply.send((Err(e), wait));
                        continue;
                    }
                };
                let (tx, rx) = async_channel::bounded(1);
                let host = client.clone();
                let dir = path.display().to_string();
                crate::runtime::runtime().spawn(async move {
                    let _ = tx.send(host.host_canonical_dir(&dir).await).await;
                });
                let Ok(Ok(dir)) = rx.recv().await else {
                    let error = ControlError::new(
                        ControlErrorCode::InvalidRequest,
                        "invalid working directory",
                    );
                    let _ = reply.send((Err(error), wait));
                    continue;
                };
                if reply.is_closed() {
                    continue;
                }
                validated = Some((client, path, PathBuf::from(dir.path)));
            }
            let result = cx.update(|cx| {
                let (app, handle, answer) = route(cx, &query)?;
                if matches!(query.command, ControlCommand::Whoami | ControlCommand::List) {
                    return Ok(Some(answer));
                }
                let ControlResult::List(list) = answer else {
                    return Err(denied());
                };
                let directory = if let Some((host, requested, canonical)) = validated {
                    let (client, path) = app.read(cx).control_directory(&query, &list)?;
                    if !Arc::ptr_eq(&client, &host) || path != requested {
                        return Err(denied());
                    }
                    Some(canonical)
                } else {
                    None
                };
                handle
                    .update(cx, |_, window, cx| {
                        app.update(cx, |app, cx| {
                            app.collaborate(&query, list, directory, &mut wait, elapsed, window, cx)
                        })
                    })
                    .map_err(|_| denied())?
            });
            let _ = reply.send((result, wait));
        }
    })
    .detach();
}

fn bind(dir: PathBuf) -> io::Result<(Service, TcpListener, String)> {
    let socket = std::net::TcpListener::bind(("127.0.0.1", 0))?;
    socket.set_nonblocking(true)?;
    let listener = TcpListener::from_std(socket)?;
    let endpoint = listener.local_addr()?.to_string();
    let admin = uuid::Uuid::new_v4().to_string();
    let discovery = dir.join(format!(
        "control-{}-{}.json",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    let mut options = std::fs::OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let file = options.open(&discovery)?;
    let service = Service {
        endpoint,
        discovery,
        windows: vec![],
        tokens: Default::default(),
        listener: None,
    };
    serde_json::to_writer(
        file,
        &serde_json::json!({"endpoint":service.endpoint,"admin_token":admin,"version":PROTOCOL_VERSION}),
    )?;
    Ok((service, listener, admin))
}

pub(crate) fn denied() -> ControlError {
    ControlError::new(
        ControlErrorCode::PermissionDenied,
        "invalid caller or scope",
    )
}

async fn serve(listener: TcpListener, admin: String, tx: async_channel::Sender<Job>) {
    let mut tasks = tokio::task::JoinSet::new();
    loop {
        while tasks.try_join_next().is_some() {}
        if tasks.len() >= 32 {
            tasks.join_next().await;
            continue;
        }
        let Ok((socket, _)) = listener.accept().await else {
            tokio::time::sleep(Duration::from_millis(100)).await;
            continue;
        };
        let admin = admin.clone();
        let tx = tx.clone();
        tasks.spawn(async move {
            let _ = connection(socket, &admin, tx).await;
        });
    }
}

async fn connection(
    mut socket: TcpStream,
    admin: &str,
    tx: async_channel::Sender<Job>,
) -> io::Result<()> {
    let mut bytes = vec![];
    let mut reader = BufReader::new((&mut socket).take(MAX_LINE_LEN as u64 + 1));
    tokio::time::timeout(Duration::from_secs(5), reader.read_until(b'\n', &mut bytes)).await??;
    let response = match decode_line::<Frame>(&bytes) {
        Ok(Frame {
            caller,
            token,
            workspace_id,
            request: Envelope::Request(request),
        }) if bytes.ends_with(b"\n") => {
            let query = Query {
                caller,
                workspace_id,
                token: (token != admin).then_some(token),
                command: request.command,
            };
            let result = if matches!(query.command, ControlCommand::Wait(_)) {
                let mut byte = [0u8; 1];
                tokio::select! {
                    result=dispatch(query,tx)=>result,
                    _=socket.read(&mut byte)=>return Ok(()),
                }
            } else {
                dispatch(query, tx).await
            };
            match result {
                Ok(value) => Response::ok(request.id, value),
                Err(e) => Response::err(request.id, e),
            }
        }
        _ => Response::err(
            0,
            ControlError::new(ControlErrorCode::InvalidRequest, "invalid control frame"),
        ),
    };
    let line = encode_line(&Envelope::Response(response)).map_err(io::Error::other)?;
    tokio::time::timeout(Duration::from_secs(5), socket.write_all(&line)).await?
}

async fn dispatch(query: Query, tx: async_channel::Sender<Job>) -> Reply {
    let timeout = match &query.command {
        ControlCommand::Wait(w) => Duration::from_millis(w.timeout_ms),
        _ => Duration::ZERO,
    };
    let query = Arc::new(query);
    let start = Instant::now();
    let mut elapsed = Duration::ZERO;
    let mut wait = WaitState::default();
    loop {
        let (reply, rx) = oneshot::channel();

        tx.try_send(Job {
            query: query.clone(),
            elapsed,
            wait,
            reply,
        })
        .map_err(|_| ControlError::new(ControlErrorCode::Internal, "control unavailable"))?;
        let unavailable = || ControlError::new(ControlErrorCode::Timeout, "window unavailable");
        let (result, returned) = tokio::time::timeout(Duration::from_secs(3), rx)
            .await
            .map_err(|_| unavailable())?
            .map_err(|_| unavailable())?;
        if let Some(result) = result? {
            return Ok(result);
        }
        wait = returned;
        tokio::time::sleep(Duration::from_millis(40).min(timeout.saturating_sub(start.elapsed())))
            .await;
        elapsed = start.elapsed();
    }
}
